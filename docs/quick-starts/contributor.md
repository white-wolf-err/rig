# Quick Start: Contributor Mode

Clone `rig`, run the full verification suite, check docs integrity, and build a static `musl` binary.

## 1. Prerequisites

- Rust `1.88+` with `rustfmt` and `clippy` (`rustup`).
- A C compiler/linker (`cc`: `build-essential` on Debian/Ubuntu, `base-devel` on Arch, `gcc` on Fedora/openSUSE, `build-base` on Alpine).
- Optional: `python3` for `scripts/check-docs.py`, `cargo-deny`, and `cargo-audit`.

## 2. Clone and run checks

```bash
git clone https://github.com/white-wolf-err/rig.git
cd rig
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test --doc --workspace
python3 scripts/check-docs.py
```

If `rig-backends` hits a transient Linux `ETXTBSY` race while spawning temp mock scripts in parallel, run:

```bash
cargo test -p rig-backends -- --test-threads=1
```

## 3. Build a static `musl` binary

```bash
./build.sh
./target/x86_64-unknown-linux-musl/release/rig --version
```

`./build.sh` adds the `musl` Rust target via `rustup` if missing, verifies `cc`, compiles with fat LTO, and checks static linkage with `ldd`.

## 4. Next steps

- Read [`AGENTS.md`](../../AGENTS.md) for non-negotiable invariants and recommended skills.
- Walk through the architecture starting at [Why rig exists](../learn/01-why-rig-exists.md).
- Pick a task in [Guides](../README.md#guides): [Add a new backend](../guides/add-a-backend.md) or [Record and replay PTY fixtures](../guides/record-and-replay-fixtures.md).
