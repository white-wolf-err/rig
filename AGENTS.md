# rig — Agent Guide

`rig` is a static-binary, cross-distro package manager TUI and CLI in Rust (`edition = "2024"`, MSRV `1.88`, `GPL-3.0-or-later`).

## Workspace Boundary (5-Crate DAG)

```text
rig            (composition root: clap CLI, tokio runtime, 60 fps loop, DEC ?2026, tracing, panic hook)
├── rig-tui        (pure TEA UI: AppState, update(), view(), Keymap, Theme, NucleoSearchEngine)
├── rig-backends   (Backend trait, QueryContext, atomic rkyv caches, 8 distro/source backends)
├── rig-exec       (unified PTY+VT engine, instance flock, privilege isolation, lock detection)
└── rig-core       (pure domain types, zero I/O, zero async)
```

- **Strict purity:** Keep `rig-tui` dependent only on `rig-core` and pure UI/matching crates. Perform all filesystem, process, network, and env I/O in `rig`, triggered by `Effect` values returned from `update()`.
- **No `unsafe`:** All workspace crates enforce `#![forbid(unsafe_code)]` (`Cargo.toml` sets `unsafe_code = "deny"`).
- **Rust 2024 modules:** Use `foo.rs` + `foo/*.rs` rather than `mod.rs` (matches `view/`, `update/`, `catalog_service/`, `runtime/`).

## Non-Negotiable Invariants

1. **Honest data (`no-fake-data`):** Drive every counter, bar, percentage, speed, ETA, package row, and status from real OS state or real process output. Without a structured progress stream (`pacman`, `dnf5`, `apk`, `zypper`, `snap`), render an indeterminate indicator paired with the live terminal pane. Keep mock/demo data strictly inside `#[cfg(test)]` or behind a non-default `demo` feature printing `"DEMO DATA"`.
2. **Single PTY + VT engine (`rig-exec`):** Route both interactive and non-interactive transactions through `PtyHandle` + `AvtEmulator`. Never block the PTY reader OS thread on UI channels (use `watch` snapshots), always drain to `EIO`/EOF instead of a post-exit timer, size/resize (`TIOCSWINSZ`) to the actual pane, and pass `LC_ALL=C` + `LANG=C` (plus `--color never` for `pacman` under monochrome/`NO_COLOR`).
3. **Credential hygiene:** Never pass plaintext passwords in env vars (`RIG_SUDO_PASS`) or argv. Scrub `SUDO_ASKPASS` and askpass socket paths before running AUR helpers (`paru`/`yay`), `curl`, `flatpak`, `snap`, or `makepkg`.
4. **Package-manager safety:**
   - Arch: prohibit partial upgrades (`pacman -Sy <pkg>`); install with `-S --needed <repo/pkg>`, upgrade with `-Syu`. Derive installed/update state from `pacman -Q` and `checkupdates`/`pacman -Qu`.
   - Identity: keep canonical `(backend, repo, scope, name)` — never collapse overlapping repos or Flatpak `system`/`user` scopes.
   - Consent: preview a dry-run plan before mutations; require exact `CONFIRM` before removing protected packages or the running kernel; never auto-install missing helpers or third-party repositories.
   - Reconciliation: emit typed `AppliedChange` values on zero exit, never string-prefix heuristics.
   - Custom repos (`rig-core::repo`): accept only validated native commands (HTTPS URLs, COPR, PPA, `.flatpakrepo`, `.repo`); never pipe remote URLs to a shell or auto-submit on paste.
5. **Cache, locks, and terminal hygiene:**
   - Caches (`rig-backends`): 32-byte aligned `RIGCAT02` header + SIMD CRC32 + `rkyv::access` (`bytecheck` — never `access_unchecked`) + temp file + `sync_all()` + atomic `rename(2)`.
   - Locks (`rig-exec`): never unlink the instance `flock` lockfile; probe APT/RPM locks with `fcntl(F_GETLK)`; never auto-delete `/var/lib/pacman/db.lck`.
   - Panic safety: under release `panic = "abort"`, `Drop` does not run on panic; `terminal_guard` panic hook must emit `EndSynchronizedUpdate`, `OSC 9;4;0`, disable bracketed paste/mouse, leave alternate screen, and disable raw mode.
6. **Honest verification reporting:** Mark unverified runtime paths explicitly with `// UNVERIFIED:` and list what was run vs. skipped. Current unverified item: live `snapd` PTY capture (Snap is documented as experimental/best-effort). Static `aarch64-unknown-linux-musl` CI builds and release uploads are verified on `ubuntu-24.04-arm`.

## Context Pointers (Load on Demand)

- **Adding/editing code concepts or checking the learning graph:** read [`docs/README.md`](docs/README.md) (index) and the matching chapter in `docs/learn/`.
- **Adding a backend, custom repo, theme/key, PTY fixture, or release:** follow the matching guide in `docs/guides/` (`add-a-backend.md`, `add-a-custom-repo.md`, `configure-themes-and-keys.md`, `record-and-replay-fixtures.md`, `release-and-packaging.md`).
- **Looking up an export signature, CLI flag, config key, env var, or keybinding:** check `docs/reference/` (`rig-core.md`, `rig-exec.md`, `rig-backends.md`, `rig-tui.md`, `cli.md`, `config.md`, `env-and-paths.md`, `keybindings.md`).
- **Using exact repo terminology:** read [`GLOSSARY.md`](GLOSSARY.md).
- **Checking banned crates, version floors, and CI gates:** read [`deny.toml`](deny.toml), [`Cargo.toml`](Cargo.toml), and [`.github/workflows/ci.yml`](.github/workflows/ci.yml) (source of truth; includes the inline honesty/purity gate).
- **Reviewing release history and shipped milestones:** read [`CHANGELOG.md`](CHANGELOG.md).

## Quality Gates

Run before finishing changes (CI mirrors these in `.github/workflows/ci.yml`):

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test --doc --workspace
python3 scripts/check-docs.py
```

When touching search, PTY, dependencies, or release packaging, also run:

```bash
cargo test --release -p rig-tui nucleo_100k
cargo test --release -p rig-exec --test overhead
./build.sh                       # static x86_64-unknown-linux-musl + ldd check
cargo deny check && cargo audit
```

Note: `rig-backends` unit tests spawn freshly written temp mock scripts; if Linux reports transient `ETXTBSY` under parallel threads, re-run `cargo test -p rig-backends -- --test-threads=1`.

## Recommended Skills

Load these skills when working on the matching branch:

| Branch | Skill | When to reach for it |
| --- | --- | --- |
| New parsers, extractors, query operators, bug fixes | `tdd` | Write a failing unit/fixture replay test first, then implement minimally. |
| Hard PTY races, lock bugs, cache corruption, visual glitches | `diagnosing-bugs` | Reproduce with real fixtures/traces before patching. |
| Crate boundaries, new backend traits, modal seams | `codebase-design` | Keep `rig-tui` pure and backend modules isolated. |
| TUI polish, modals, focus/selection, progress UX | `emil-design-eng` | Tighten hierarchy, press/selection clarity, and honest transitions. |
| Distro CLI flags, man pages, crate APIs | `research` | Verify primary docs (`man`, official docs) before writing any parser. |
| Branch / PR review | `code-review` | Audit diffs against repo invariants and originating spec. |
| Updating `docs/`, `GLOSSARY.md`, or `AGENTS.md` | `perfect-docs`, `writing-for-agents` | Preserve one-home-per-fact, learning-graph order, and tight pointers; then run `python3 scripts/check-docs.py`. |
| Writing pull request bodies | `pr` | Structure concise PR descriptions with verification notes. |

## Release Contract

GitHub Releases (`white-wolf-err/rig`, `--latest`) must attach static binary `rig` (`x86_64-unknown-linux-musl`), optional `rig-arm64` (`aarch64-unknown-linux-musl`), and `SHA256SUMS` (`<sha256>  rig`) for automated installers. See [`docs/guides/release-and-packaging.md`](docs/guides/release-and-packaging.md).
