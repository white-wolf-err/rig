# Add a New Backend

Add a new package manager module to `rig-backends` and register it with `rig` without leaking OS code into `rig-tui`.

**What it assumes:** [Domain and identity](../learn/02-domain-and-identity.md), [Execution engine](../learn/03-execution-engine.md), [Backends and safety](../learn/04-backends-and-safety.md#backend-trait), and [Caches and operations](../learn/05-caches-and-operations.md#rigcat02-caches).

## 1. Record real CLI output first

Never invent command output formats or progress streams. Follow [Record and replay PTY fixtures](record-and-replay-fixtures.md) to capture install, upgrade, remove, info, and failure outputs under `tests/fixtures/<backend>/`.

## 2. Add the backend identifier

Add a variant to [`BackendId`](../reference/rig-core.md#backendid) in `crates/rig-core/src/identity.rs`, updating its `as_str()` and `display_name()` arms.

## 3. Create the backend module

Create `crates/rig-backends/src/<name>.rs` and re-export its public types from `crates/rig-backends/src/lib.rs`:

1. Define `<Name>BackendConfig` with `probe_system()` using [`find_in_path`](../reference/rig-exec.md#find_in_path) (never auto-install missing tools).
2. Implement [`Backend`](../reference/rig-backends.md#backend) for `<Name>Backend`:
   - `sync_snapshot`: run independent queries concurrently and deduplicate via [`QueryContext`](../reference/rig-backends.md#querycontext).
   - `plan_tx`: compute a dry-run [`TxPlan`](../reference/rig-core.md#txplan) with sizes, warnings, and conflicts before mutating.
   - `build_tx_command` / `build_tx_commands`: pass `LC_ALL=C`, `LANG=C`, and `--` before package names.
   - `check_locks`: inspect real OS locks (`fcntl(F_GETLK)` or `/proc`), returning [`LockStatus`](../reference/rig-core.md#lockstatus) without deleting lockfiles.
   - `protected_packages`: include the package manager itself, init/libc, and [`is_running_kernel_package`](../reference/rig-backends.md#is_running_kernel_package) matches.
   - `make_progress_extractor`: return a [`ProgressExtractor`](../reference/rig-backends.md#progressextractor). Use [`ProgressSignal`](../reference/rig-core.md#progresssignal) `Indeterminate` unless the tool emits a verified structured stream.
3. Add a `default_<name>_source_stamps()` function returning real [`SourceStamp`](../reference/rig-backends.md#sourcestamp) entries for cache invalidation.
4. Mark any unverified runtime branch explicitly with `// UNVERIFIED:` and return [`ValidationStatus`](../reference/rig-core.md#validationstatus) `Unverified` honestly.

## 4. Register in `rig`

1. Add the optional field to `HostBackends` in `crates/rig/src/catalog_service.rs` (handling strict `--backend` / `--source` scoping and `primary_backend()`).
2. Wire `default_<name>_source_stamps()` into `primary_source_stamps()`.
3. Update `crates/rig/src/cli.rs` help text and `crates/rig/src/ops.rs` (`rig doctor`) if the backend exposes new host diagnostics.
4. Add unit tests covering every parser, lock check, protection rule, and chunk-invariant fixture replay.

## 5. Verify

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p rig-backends -- --test-threads=1
cargo test --workspace
python3 scripts/check-docs.py
```

Update `docs/reference/rig-backends.md` and `docs/learn/04-backends-and-safety.md` with the new exports and honest verification status.
