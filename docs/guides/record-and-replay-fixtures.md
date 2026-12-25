# Record and Replay PTY Fixtures

Capture authentic PTY byte streams from real package managers and verify that extractors remain chunk-invariant and honest.

**What it assumes:** [Terminal snapshots](../learn/03-execution-engine.md#terminal-snapshots), [Progress signals and honesty](../learn/03-execution-engine.md#progress-signals-and-honesty), and [Backends and safety](../learn/04-backends-and-safety.md).

## 1. Record a real command

Run the real package manager inside `script` (or inside a rootless `podman` container) with `LC_ALL=C` and `LANG=C`:

```bash
LC_ALL=C LANG=C script -q -c 'pacman -Si bash' tests/fixtures/pacman/info-bash.bytes
```

For APT structured progress, also capture the `APT::Status-Fd=3` stream to a matching `.statusfd` sidecar file.

Never invent, hand-edit, or synthesize `.bytes` or `.statusfd` fixtures. If a distro tool cannot be run locally, document the gap with `// UNVERIFIED:` instead.

## 2. Record metadata sidecar

Add a `<case>.meta.json` sidecar file recording the exact command, package manager version, distro/container image, and terminal dimensions used during capture.

## 3. Write a chunk-invariant replay test

Feed the fixture through [`AvtEmulator`](../reference/rig-exec.md#avtemulator) and the backend's [`ProgressExtractor`](../reference/rig-backends.md#progressextractor) using multiple chunk sizes (`1` byte, `7` bytes, `4096` bytes, and whole file):

1. Assert the final [`ProgressState`](../reference/rig-core.md#progressstate) matches across every chunk size.
2. Assert `finished_pkgs <= total_pkgs` whenever `total_pkgs` is `Some`.
3. Assert percentages and completed phases never regress.
4. Assert no progress advances when zero new bytes arrive.

See existing replay tests in `crates/rig-backends/src/{arch,apt,dnf}.rs` and `crates/rig-exec/tests/overhead.rs`.

## 4. Run benchmarks and overhead gates

```bash
cargo test --release -p rig-exec --test overhead
cargo bench -p rig-exec --bench vt_replay -- --noplot
```
