# Rust Crate Ecosystem Audit & Static `musl` Linking Research (Phase R3)

> **Query date:** `2026-12-19` (`2026-12-19T08:35:56Z`)
> **Method & scope:** Every version, release date, declared MSRV (`rust_version`), edition, license, dependency tree, and advisory below was fetched live from primary sources: the crates.io REST API (`https://crates.io/api/v1/crates/<name>` and `/<version>/dependencies`), `rustsec/advisory-db` (`https://api.github.com/repos/rustsec/advisory-db/git/trees/main?recursive=1` and raw advisory files), upstream `Cargo.toml` / `CHANGELOG.md` / `BREAKING-CHANGES.md` / `README.md` / `src/lib.rs`, GitHub API & `commits.atom` feeds, and `doc.rust-lang.org`.
> **Honesty note on `musl` checks:** Neither `x86_64-unknown-linux-musl` nor `aarch64-unknown-linux-musl` is installed on this host, and no workspace `Cargo.toml` exists yet. Therefore, `musl Static` ratings are derived from **dependency-graph and manifest inspection** (checking for C libraries, `build.rs` toolchains, `links = ...`, `openssl`, `ring`, `dbus`, X11/Wayland, etc.), **not** a completed cross-compile test build. A Phase R4/M0 spike must still run the actual static build in CI.

---

## 1. Local Host & Toolchain Check (Read-Only)

| Check | Result (`2026-12-19`) |
| --- | --- |
| `rustc --version` | `rustc 1.100.1 (20ddd0171 2026-11-25)` |
| `cargo --version` | `cargo 1.100.1 (3acc79c0c 2026-11-05)` |
| `rustup toolchain list` | `stable-x86_64-unknown-linux-gnu (active, default)` |
| `rustup target list --installed` | `x86_64-unknown-linux-gnu` **only** (`x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` are **not installed**) |
| `which musl-gcc cross zig clang lld mold gcc` | Present: `/usr/bin/clang`, `/usr/bin/lld`, `/usr/bin/gcc`. Missing: `musl-gcc`, `cross`, `zig`, `mold` |
| `which cargo-deny cargo-audit` | Both **missing** |

### Rust `musl` Target Tier Status
Per [The rustc book — Platform Support](https://doc.rust-lang.org/rustc/platform-support.html), both `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` are **Tier 2 with Host Tools** and ship **musl 1.2.5**.
- To build locally for `x86_64-unknown-linux-musl` later: `rustup target add x86_64-unknown-linux-musl` (for pure-Rust + `rustix`/bundled-musl crates, `rustc`'s bundled `rust-lld` can often link without `musl-gcc`, though any crate compiling C via `cc` needs a musl C compiler or `zig`/`cross`).
- For `aarch64-unknown-linux-musl`, use `cross` (with container/podman) or an aarch64 musl sysroot/linker (`cargo-zigbuild` or Alpine/musl-cross toolchain).

---

## 2. Executive Summary & Action Items

**Headline discoveries vs. older memory/assumptions:**
1. **`bincode` is permanently unmaintained and intentionally broken at `3.0.0`.** `bincode 3.0.0` (`2025-12-16`) has `0` dependencies, `RUSTSEC-2025-0141` (`informational = "unmaintained"`), and its `src/lib.rs` is literally `compile_error!("https://xkcd.com/2347/");`. **Replace** with `rkyv` (`>= 0.8.18`) for mmap zero-copy catalog caches and/or `postcard` (`1.2.0`, watching `2.0.0-rc.5`) or `wincode` (`0.6.3`) for small serializable state.
2. **`tui-textarea` (`0.7.0`, `2024-10-22`) is stalled and incompatible with `ratatui 0.30`.** It targets `ratatui? ^0.29.0` and `crossterm? ^0.28`. **Replace** with the official Ratatui-org fork **`ratatui-textarea 0.9.5`** (`2026-11-28`, targets `ratatui-core ^0.1.1` / `ratatui-widgets ^0.3.1`), or use **`tui-input 0.15.6`** (`2026-12-11`, targets `ratatui? ^0.30.2` / `crossterm? ^0.29.0`) for single-line search/confirm inputs.
3. **`tui-term 0.3.4` (`2026-04-07`) has a live `vt100` version split between crates.io and `master`.** The published `0.3.4` crate depends on `vt100? ^0.16.2`, while latest `vt100` is **`0.18.1`** (`2026-10-19`). GitHub `master` already bumped to `vt100 = "0.18.1"` and `rust-version = "1.88.0"` (PR #390 merged `2026-12-07`), but **no new crates.io release has been cut yet**. Using `tui-term = "0.3.4"` alongside `vt100 = "0.18.1"` causes duplicate `vt100` crates and type mismatches.
4. **`wezterm-term` is NOT published on crates.io (`HTTP 404`)** and drags in heavy GUI/media deps (`image`, `csscolorparser`, `wezterm-bidi`, `wezterm-surface` with `use_image`, `termwiz`). Do not use.
5. **Active 2026 RustSec advisories require strict minimum version floors** even on healthy crates:
   - `tokio >= 1.54.2` (`RUSTSEC-2026-0384` fixed in `1.54.1`; `RUSTSEC-2026-0386` fixed in `1.53.3`; `RUSTSEC-2025-0023` fixed in `1.44.2`).
   - `rkyv >= 0.8.18` (5 advisories in 2026: `0001` in `0.8.13`, `0122` in `0.8.16`, `0233`/`0234`/`0235` in `0.8.17`).
   - `memmap2 >= 0.9.12` (`RUSTSEC-2026-0186` fixed in `0.9.11`).
   - `rustix >= 1.1.6` (`RUSTSEC-2026-0486` fixed in `1.1.6`).
   - `tracing-subscriber >= 0.3.24` (`RUSTSEC-2025-0055` / `CVE-2025-58160` fixed in `0.3.20`).
6. **`portable-pty 0.9.0` (`2025-02-11`) lags `wezterm/wezterm` (`2026-12-18`) and pins `nix ^0.28`**, which duplicates `nix` if the workspace uses `nix 0.31.4`. For Linux-only `rig v2`, **`pty-process 0.5.4`** (`2026-10-19`, same author as `vt100`, only `rustix ^1.1.5` + optional `tokio ^1.53.3`) is dramatically leaner and avoids `nix` duplication entirely.
7. **License allowlist gotchas for `cargo-deny`:** `nucleo` and `nucleo-matcher` are strictly **`MPL-2.0`** (not dual-licensed), `throbber-widgets-tui` is **`Zlib`**, and `rustix` / `rustix-openpty` use `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT`.
8. **`ratatui 0.30.2` is modularized** into `ratatui-core 0.1.2`, `ratatui-widgets 0.3.2`, `ratatui-crossterm 0.1.2`, `ratatui-termina 0.1.0`, `ratatui-termion 0.1.2`, `ratatui-termwiz 0.1.2`, `ratatui-macros 0.7.2` (MSRV **`1.88.0`**, edition **`2024`**). `ratatui 0.31.0` is in progress (listed in `BREAKING-CHANGES.md` on `main`).
9. **No C/OpenSSL/ring/dbus blockers in the recommended runtime dependency set.** The only `ring` dependency seen in this audit is inside `cargo-deny 0.22.3` (CI tool only, not linked into `rig`). `signal-hook 0.4.x` has an *optional* `cc` dep, and `alacritty_terminal` uses `signal-hook ^0.4.3` while `crossterm 0.29.0` uses `signal-hook ^0.3.17` (avoid pulling both).

---

## 3. Summary Audit Table

All versions queried from crates.io API on `2026-12-19`. "Maintenance" combines crates.io release date and upstream latest commit date (where retrieved).

| Crate | Latest Stable | Last Release | MSRV | License | Maintenance | Ratatui Compat | musl Static | Recommendation |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `ratatui` | `0.30.2` | `2026-06-19` | `1.88.0` | `MIT` | Active (`2026-12-18`) | Self (umbrella) | OK (pure Rust + backend) | **Keep** (pin `0.30.2`; apps use umbrella, internal widget crates can use `ratatui-core`) |
| `ratatui-core` | `0.1.2` | `2026-06-19` | `1.88.0` | `MIT` | Active (`2026-12-18`) | Self (core) | OK (pure Rust) | **Keep** (use in library/widget crates) |
| `ratatui-widgets` | `0.3.2` | `2026-06-19` | `1.88.0` | `MIT` | Active (`2026-12-18`) | Self (widgets) | OK (pure Rust) | **Keep** (via `ratatui` or directly) |
| `ratatui-crossterm` | `0.1.2` | `2026-06-19` | `1.88.0` | `MIT` | Active (`2026-12-18`) | Self (backend) | OK (`rustix`/`libc`) | **Keep** (via `ratatui` default `crossterm` = `0.29`) |
| `ratatui-termina` | `0.1.0` | `2026-06-19` | `1.88.0` | `MIT` | Active (`2026-12-18`) | Self (backend) | OK (`rustix`/`libc`) | **Defer** (new in `0.30.2`; pins `termina ^0.3` while `termina` is `0.4.0`) |
| `ratatui-termion` | `0.1.2` | `2026-06-19` | `1.88.0` | `MIT` | Active (`2026-12-18`) | Self (backend) | OK (Unix only) | **Defer** (Linux-only alternative, unnecessary vs `crossterm`) |
| `ratatui-termwiz` | `0.1.2` | `2026-06-19` | `1.88.0` | `MIT` | Active (`2026-12-18`) | Self (backend) | Caution (38 deps via `termwiz`) | **Defer** (heavy dep tree) |
| `ratatui-macros` | `0.7.2` | `2026-06-19` | None declared | `MIT` | Active (`2026-12-18`) | `ratatui-core ^0.1.2` | OK (macros only) | **Keep** (optional, via `ratatui` default `macros`) |
| `crossterm` | `0.29.0` | `2025-04-05` | `1.63.0` | `MIT` | Active (`2026-12-11`) | Yes (default in `0.30.2`) | OK (`rustix ^1`, `mio ^1`, `signal-hook ^0.3`) | **Keep** |
| `tokio` | `1.54.2` | `2026-12-11` | `1.85` | `MIT` | Active | N/A | OK (`libc`, `mio`, `socket2`, `signal-hook-registry`) | **Keep** (pin `>= 1.54.2` for 2026 advisories) |
| `portable-pty` | `0.9.0` | `2025-02-11` | None declared | `MIT` | Slow crate release (repo `2026-12-18`) | N/A | OK (`libc`, `nix ^0.28`, `serial2`, `filedescriptor`) | **Replace** (Linux-only rig -> `pty-process 0.5.4`; Keep only if Windows ConPTY needed) |
| `pty-process` | `0.5.4` | `2026-10-19` | None declared | `MIT` | Active | N/A | OK (`rustix ^1.1.5`, opt `tokio`) | **Keep (recommended replacement)** for Unix/Linux PTYs |
| `rustix-openpty` | `0.2.0` | `2025-03-06` | `1.63` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | Stable / low-churn | N/A | OK (`rustix ^1.0`) | **Defer** (use if writing custom PTY wrapper without `pty-process`) |
| `ptyprocess` | `0.5.0` | `2025-09-12` | None declared | `MIT` | Moderate | N/A | OK (`nix ^0.26`) | **Replace / Skip** (pins stale `nix ^0.26`) |
| `vt100` | `0.18.1` | `2026-10-19` | `1.85` | `MIT` | Active (`2026-10-19`) | Via `tui-term` (see caveat!) or custom widget | OK (pure Rust, 3 req deps) | **Keep** (preferred lightweight VT grid) |
| `alacritty_terminal` | `0.26.0` | `2026-04-06` | `1.85.0` | `Apache-2.0` | Active (`2026-12-10`) | Manual adapter | OK on Linux (`rustix`, `polling`, `signal-hook ^0.4`, no GUI deps) | **Defer** (only if `vt100` lacks needed escape/reflow fidelity; duplicates `signal-hook` major) |
| `wezterm-term` | *Not on crates.io* (404) | N/A (`0.1.0` in git) | N/A | `MIT` | Active in monorepo (`2026-12-18`) | Manual adapter | Caution (pulls `image`, `termwiz`, etc.) | **Replace / Reject** (not published on crates.io; heavy) |
| `termwiz` | `0.23.3` | `2025-03-20` | None declared | `MIT` | Slow crate release (repo `2026-12-18`) | Via `ratatui-termwiz` | Caution (38 deps incl. `nix ^0.29`, `pest`, `fancy-regex`) | **Defer** (overweight for embedded pane) |
| `vte` | `0.15.0` | `2025-02-02` | `1.62.1` | `Apache-2.0 OR MIT` | Stable / low-churn | Parser only (no grid) | OK (pure Rust, `arrayvec`, `memchr`) | **Keep (transitive)** (used by `vt100` & `alacritty_terminal`) |
| `avt` | `0.21.0` | `2026-11-17` | `1.86.0` | `Apache-2.0` | Active (`2026-11-17`) | Manual adapter | OK (only `unicode-width ^0.2`) | **Defer** (worth evaluating if `vt100` falls short) |
| `tui-term` | `0.3.4` | `2026-04-07` | `1.86.0` (`1.88.0` on `master`) | `MIT` | Active (`2026-12-07`) | Yes (`ratatui-core ^0.1`, `ratatui-widgets ^0.3`), **but** crates.io pins `vt100 ^0.16.2` | OK (pure Rust unless `unstable` pulls `portable-pty`) | **Defer / Pin carefully** (render `vt100::Screen` directly until `tui-term` publishes `vt100 0.18` support, or pin `vt100 = "0.16.2"`) |
| `ansi-to-tui` | `9.0.0` | `2026-11-26` | `1.88` | `MIT` | Active | Yes (`ratatui-core ^0.1.2`) | OK (pure Rust) | **Defer** (useful only for static ANSI log strings, not live PTYs) |
| `nucleo` | `0.5.0` | `2024-04-02` | None declared | **`MPL-2.0`** | Slow release (commit `2026-06-22`) | N/A | OK (pure Rust, `parking_lot ^0.12`, `rayon`) | **Keep** (evaluate `MPL-2.0` policy + note API may change before 1.0) |
| `nucleo-matcher` | `0.3.1` | `2024-02-20` | None declared | **`MPL-2.0`** | Feature-complete (commit `2026-06-22`) | N/A | OK (pure Rust, `memchr`, opt `unicode-segmentation`) | **Keep** (preferred if rig manages its own worker thread) |
| `tachyonfx` | `0.25.3` | `2026-12-05` | None declared | `MIT` | Active (`2026-12-05`) | Yes (`ratatui-core ^0.1.2`) | OK (pure Rust) | **Keep / Optional** (ensure `reduced_motion` disables it) |
| `throbber-widgets-tui` | `0.11.1` | `2026-06-19` | `1.88.0` | **`Zlib`** | Active (`2026-08-19`) | Yes (`ratatui ^0.30`) | OK (pure Rust) | **Keep** (allow `Zlib` in `cargo-deny`; disable `rand` feature if unused) |
| `tui-input` | `0.15.6` | `2026-12-11` | None declared | `MIT` | Active (`2026-12-15`) | Yes (`ratatui? ^0.30.2`, `crossterm? ^0.29.0`) | OK (pure Rust) | **Keep** (for single-line search/filter/`CONFIRM` inputs) |
| `tui-textarea` | `0.7.0` | `2024-10-22` | `1.56.1` | `MIT` | **Stalled** (commit `2024-12-01`) | **NO** (`ratatui? ^0.29.0`, `crossterm? ^0.28`) | OK (if unused deps avoided) | **Replace** -> `ratatui-textarea` (or `tui-input` if single-line) |
| `ratatui-textarea` | `0.9.5` | `2026-11-28` | `1.86.0` | `MIT` | Active (`2026-11-28`) | Yes (`ratatui-core ^0.1.1`, `ratatui-widgets ^0.3.1`, `ratatui-crossterm? ^0.1.1`) | OK (pure Rust) | **Keep (replacement)** only if multi-line input is actually needed |
| `edtui` | `0.11.11` | `2026-12-06` | None declared | `MIT` | Active (`2026-12-06`) | Yes (`ratatui-core ^0.1`, `ratatui-widgets ^0.3.0`) | OK (avoid `arboard` clipboard feature) | **Defer** (vim-modal editor, overkill for package manager) |
| `clap` | `4.6.10` | `2026-11-24` | `1.85` | `MIT OR Apache-2.0` | Active | N/A | OK (pure Rust) | **Keep** |
| `serde` | `1.0.230` | `2026-12-08` | `1.71` | `MIT OR Apache-2.0` | Active | N/A | OK (pure Rust) | **Keep** |
| `toml` | `1.2.3+spec-1.1.0` | `2026-11-25` | `1.85` | `MIT OR Apache-2.0` | Active | N/A | OK (pure Rust) | **Keep** |
| `directories` | `6.0.0` | `2025-01-12` | None declared | `MIT OR Apache-2.0` | Low-churn (commit `2025-01-12`) | N/A | OK (`dirs-sys` -> `libc`) | **Keep or Replace** with `etcetera` / `xdg` (see notes on `dirs` move to Codeberg) |
| `xdg` | `3.0.0` | `2025-05-04` | `1.60.0` | `Apache-2.0 OR MIT` | Active (`2026-11-27`) | N/A | OK (0 required deps) | **Keep** (strong fit for Linux-only rig; note v3 breaking changes) |
| `etcetera` | `0.11.0` | `2025-10-28` | `1.87.0` | `MIT OR Apache-2.0` | Active (`2026-11-14`) | N/A | OK (0 Unix runtime deps) | **Keep (alternative)** if macOS/cross-platform XDG flexibility is desired |
| `rkyv` | `0.8.18` | `2026-08-05` | `1.81` | `MIT` | Active (`2026-09-25`) | N/A | OK (pure Rust) | **Keep** (pin `>= 0.8.18` for 5 2026 advisories; keep `bytecheck` enabled!) |
| `bincode` | `3.0.0` | `2025-12-16` | `1.85.0` | `MIT` | **UNMAINTAINED** (`RUSTSEC-2025-0141`, stub `compile_error!`) | N/A | N/A (will not compile) | **Replace** -> `rkyv` / `postcard` / `wincode` |
| `postcard` | `1.2.0` *(pre `2.0.0-rc.5`)* | `2026-11-21` | `1.88` | `MIT OR Apache-2.0` | Active (`2026-12-15`) | N/A | OK (pure Rust, `no_std`) | **Keep** (for small non-mmap state/IPC/config blobs; watch `2.0` RC) |
| `wincode` | `0.6.3` | `2026-10-13` | `1.89.0` | `Apache-2.0` | Active | N/A | OK (pure Rust) | **Defer** (recommended only if bincode wire compatibility is required) |
| `bitcode` | `0.6.9` | `2025-12-18` | `1.70` | `MIT OR Apache-2.0` | Moderate | N/A | OK (pure Rust) | **Defer** (tiny payloads, unstable format across versions) |
| `memmap2` | `0.9.12` | `2026-10-21` | `1.65` | `MIT OR Apache-2.0` | Active | N/A | OK (`libc`) | **Keep** (pin `>= 0.9.12` for `RUSTSEC-2026-0186`; document mmap SIGBUS safety) |
| `thiserror` | `2.0.21` | `2026-09-23` | `1.77` | `MIT OR Apache-2.0` | Active | N/A | OK (proc-macro + pure Rust) | **Keep** |
| `color-eyre` | `0.6.5` | `2025-05-30` | `1.65.0` | `MIT OR Apache-2.0` | Active (`2026-12-16`) | N/A | OK (`backtrace` uses `addr2line`/`gimli`/`object`/`libc`) | **Keep** (see `panic = "abort"` + `strip = true` caveats in Section 6!) |
| `tracing` | `0.1.45` | `2026-12-14` | `1.71.0` | `MIT` | Active | N/A | OK (pure Rust) | **Keep** |
| `tracing-subscriber` | `0.3.24` | `2026-12-14` | `1.71.0` | `MIT` | Active | N/A | OK (pure Rust) | **Keep** (pin `>= 0.3.24` for `RUSTSEC-2025-0055`) |
| `tracing-appender` | `0.2.6` | `2026-12-15` | `1.63.0` | `MIT` | Active | N/A | OK (pure Rust) | **Keep** (remember to hold `WorkerGuard` until exit) |
| `insta` | `1.49.0` | `2026-10-03` | `1.66.0` | `Apache-2.0` | Active | Pairs with `TestBackend` | Dev-dep only | **Keep** |
| `proptest` | `1.12.0` | `2026-10-10` | `1.88` | `MIT OR Apache-2.0` | Active | N/A | Dev-dep only | **Keep** |
| `criterion` | `0.8.2` | `2026-02-04` | `1.86` | `Apache-2.0 OR MIT` | Active | N/A | Dev-dep only (`plotters` opt) | **Keep** |
| `rustix` | `1.1.6` | `2026-10-27` | `1.65` | `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | Active (`2026-11-30`) | N/A | **Excellent** (linux raw syscalls + `libc` fallback) | **Keep** (pin `>= 1.1.6` for `RUSTSEC-2026-0486`) |
| `nix` | `0.31.4` | `2026-11-17` | `1.69` | `MIT` | Active (`2026-11-17`) | N/A | OK (`libc ^0.2.186`) | **Defer / Minimize** (prefer `rustix` unless a specific API is missing) |
| `secrecy` | `0.10.3` | `2024-10-09` | `1.60` | `Apache-2.0 OR MIT` | Active monorepo (`2026-12-06`; `main` bumped ed `2024`) | N/A | OK (`zeroize ^1.6`) | **Keep** (if handling passwords/tokens/askpass) |
| `zeroize` | `1.9.2` | `2026-11-17` | `1.85` | `Apache-2.0 OR MIT` | Active | N/A | OK (pure Rust) | **Keep** |
| `rayon` | `1.12.0` | `2026-04-14` | `1.80` | `MIT OR Apache-2.0` | Active (`2026-10-27`) | N/A | OK (pure Rust) | **Keep** (also pulled transitively by `nucleo`) |
| `async-trait` | `0.1.92` | `2026-08-08` | `1.71` | `MIT OR Apache-2.0` | Active | N/A | OK (proc-macro, 0 runtime deps) | **Keep** if `dyn Backend` is required (see Section 4.16!) |
| `cargo-deny` | `0.22.3` | `2026-12-03` | **`1.95.0`** | `MIT OR Apache-2.0` | Active (`2026-12-08`) | N/A | Tooling only (depends on `ring ^0.17`) | **Install for CI** (host `1.100.1` satisfies MSRV `1.95.0`) |
| `cargo-audit` | `0.23.0` | `2026-11-10` | `1.88` | `Apache-2.0 OR MIT` | Active (`2026-12-17`) | N/A | Tooling only | **Install for CI** (overlaps with `cargo-deny check advisories`) |

---

## 4. Detailed Per-Crate Notes

### 4.1 TUI: `ratatui` & Modular Workspace Crates, `crossterm`, `termina`

- **`ratatui` `0.30.2`** (`2026-06-19`, ed `2024`, MSRV `1.88.0`, `MIT`)
  - Sources: [crates.io/api/v1/crates/ratatui](https://crates.io/api/v1/crates/ratatui), [github.com/ratatui/ratatui](https://github.com/ratatui/ratatui), [BREAKING-CHANGES.md](https://raw.githubusercontent.com/ratatui/ratatui/main/BREAKING-CHANGES.md), [ratatui/Cargo.toml](https://raw.githubusercontent.com/ratatui/ratatui/main/ratatui/Cargo.toml), [ratatui/src/init.rs](https://raw.githubusercontent.com/ratatui/ratatui/main/ratatui/src/init.rs).
  - **Modularization:** As of `0.30.0`, `ratatui` is an umbrella re-exporting:
    - `ratatui-core 0.1.2` (traits, `Buffer`, `Rect`, `Layout`, `Style`, `Line`, `Span`, `Widget`, `StatefulWidget`)
    - `ratatui-widgets 0.3.2` (built-in widgets)
    - `ratatui-crossterm 0.1.2` (`crossterm_0_28` or default `crossterm_0_29`)
    - `ratatui-termina 0.1.0` (new in `0.30.2`, Helix's `termina` backend; **caveat:** requires `termina ^0.3`, while latest `termina` is `0.4.0`)
    - `ratatui-termion 0.1.2` (Unix-only `termion ^4`)
    - `ratatui-termwiz 0.1.2` (`termwiz ^0.23`)
    - `ratatui-macros 0.7.2`
  - **Default features in `0.30.2`:** `default = ["all-widgets", "crossterm", "layout-cache", "macros", "underline-color"]`, where `crossterm = ["crossterm_0_29"]`.
  - **Breaking changes vs. older memory (`<= 0.29`):**
    - `layout::Alignment` renamed to **`layout::HorizontalAlignment`**.
    - `block::Title` removed.
    - `List::highlight_symbol` accepts `Into<Line>` instead of `&str`.
    - `Backend` requires associated `Error` type and `clear_region` method; `TestBackend` uses `core::convert::Infallible` instead of `std::io::Error`.
    - Disabling `default-features` disables **`layout-cache`** (re-enable explicitly if trimming features!).
    - `0.30.1`: bumped MSRV from `1.86.0` to **`1.88.0`**; added `Block::shadow`, `CellDiffOption`, `FilledLine`/`GraphType::Area`.
    - `0.30.2`: fixed `Send`/`Sync` regression introduced by `Block::shadow` in `0.30.1`; added `ratatui-termina`.
    - From `0.28`/`0.29`: `Frame::size` -> `Frame::area`, `Backend::size` returns `Size`, `Table::highlight_style` -> `Table::row_highlight_style`, `Sparkline::data` takes `IntoIterator<Item = SparklineBar>`.
  - **Watch ahead:** `BREAKING-CHANGES.md` on `main` already lists upcoming **`v0.31.0`** changes (`ratatui-calendar` split out — note `ratatui-calendar 0.0.0` placeholder exists on crates.io — `Paragraph::scroll` taking `(usize, usize)`, `HighlightSpacing` split, `Backend` cursor save/restore, `ScrollByRegion`).
  - **Workspace design tip:** Application binary crate uses `ratatui = "0.30.2"`, while reusable widget crates can depend on `ratatui-core = "0.1.2"` (+ `ratatui-widgets = "0.3.2"`) to match ecosystem conventions and stay compatible across patch updates.
- **`crossterm` `0.29.0`** (`2025-04-05`, ed `2021`, MSRV `1.63.0`, `MIT`)
  - Sources: [crates.io/api/v1/crates/crossterm](https://crates.io/api/v1/crates/crossterm), [github.com/crossterm-rs/crossterm](https://github.com/crossterm-rs/crossterm) (latest commit `2026-12-11`).
  - Unix deps: `rustix ^1`, `bitflags ^2.9`, `parking_lot ^0.12`, optional `libc`, `mio ^1.0`, `signal-hook ^0.3.17`, `signal-hook-mio ^0.2.4`, `filedescriptor ^0.8`, `futures-core ^0.3` (for `event-stream`). Pure Rust / `libc` — clean musl story.
  - Note: `crossterm 0.29` is the default matched by `ratatui 0.30.2`. Enabling `event-stream` pulls `futures-core` + `mio` + `signal-hook-mio`.
- **`termina` `0.4.0`** (`2026-08-31`, ed `2021`, MSRV `1.71`, `MIT OR MPL-2.0`)
  - Sources: [crates.io/api/v1/crates/termina](https://crates.io/api/v1/crates/termina), [github.com/helix-editor/termina](https://github.com/helix-editor/termina). Only 6 deps (`rustix ^1`, `signal-hook ^0.3`, `parking_lot ^0.12`, `bitflags ^2`, opt `futures-core`). Worth tracking once `ratatui-termina` updates from `^0.3` to `^0.4`.

### 4.2 Async Runtime: `tokio`

- **`tokio` `1.54.2`** (`2026-12-11`, ed `2021`, MSRV `1.85`, `MIT`)
  - Sources: [crates.io/api/v1/crates/tokio](https://crates.io/api/v1/crates/tokio), [github.com/tokio-rs/tokio](https://github.com/tokio-rs/tokio).
  - **2025–2026 RustSec advisories (all patched by `1.54.2`):**
    - [`RUSTSEC-2026-0384`](https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/tokio/RUSTSEC-2026-0384.md) (`CVE-2026-115567`, `GHSA-5wjr-9356-4wc8`): race condition / UAF in `tokio::time::Interval::poll_tick` on multi-threaded runtime in `1.54.0`; patched `>= 1.54.1`.
    - [`RUSTSEC-2026-0386`](https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/tokio/RUSTSEC-2026-0386.md): `AsyncFd::new` / `with_interest` / `try_new` / `try_with_interest` I/O-safety unsoundness with `AsRawFd`; patched `>= 1.51.6, < 1.52.0` and `>= 1.53.3`.
    - [`RUSTSEC-2025-0023`](https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/tokio/RUSTSEC-2025-0023.md) (`GHSA-rr8g-9fpq-6wmg`): `broadcast` channel cloned `!Sync` values concurrently; patched `>= 1.44.2` (and backports).
  - **Feature hygiene:** Do not use `features = ["full"]`; enable only needed features (e.g., `rt-multi-thread` or `rt`, `macros`, `sync`, `time`, `process`, `io-util`, `signal`, `fs`). Unix deps are `libc`, `mio ^1.2`, `socket2 ^0.6.3`, `signal-hook-registry ^1.1.1`, `parking_lot ^0.12` — all clean for musl.

### 4.3 PTY Management: `portable-pty` & Alternatives

- **`portable-pty` `0.9.0`** (`2025-02-11`, ed `2018`, MSRV none declared, `MIT`)
  - Sources: [crates.io/api/v1/crates/portable-pty](https://crates.io/api/v1/crates/portable-pty), [wezterm/pty/Cargo.toml](https://raw.githubusercontent.com/wezterm/wezterm/main/pty/Cargo.toml), [github.com/wezterm/wezterm](https://github.com/wezterm/wezterm) (monorepo latest commit `2026-12-18`).
  - **Caveats:** No crates.io release in ~22 months (`0.9.0`). Pulls `anyhow ^1.0`, `downcast-rs ^1.0`, `filedescriptor ^0.8.3`, `libc ^0.2`, `log ^0.4`, **`nix ^0.28`** (2 major versions behind `0.31.4`), `serial2 ^0.2`, `shell-words ^1.1`, plus Windows-only crates on Windows targets. Still musl-clean on Linux (`libc` + `filedescriptor` + `serial2` only link libc).
  - Also exposes a synchronous, blocking API — always run reader on a dedicated OS thread (matching `rust-tui-conventions`).
- **`pty-process` `0.5.4`** (`2026-10-19`, ed `2024`, MSRV none declared, `MIT`) — **Recommended for Linux-only rig v2**
  - Sources: [crates.io/api/v1/crates/pty-process](https://crates.io/api/v1/crates/pty-process), [git.tozt.net/pty-process/plain/Cargo.toml](https://git.tozt.net/pty-process/plain/Cargo.toml).
  - Maintained by Jesse Luehrs (`doy`), same author as `vt100`. Only **2 dependencies**: `rustix = { version = "1.1.5", features = ["pty", "process", "fs", "termios"] }` and optional `tokio = { version = "1.53.3", ... }` behind feature `async`.
  - **Trade-off:** Unix-only (no Windows ConPTY). Perfect for a Linux package manager (`pacman`, `apt`, `dnf`, etc.); keep `portable-pty` only if Windows support is ever required.
- **Other alternatives:**
  - `rustix-openpty 0.2.0` (`2025-03-06`, ed `2021`, MSRV `1.63`, `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT`) — minimal low-level `openpty` wrapper over `rustix ^1.0`.
  - `ptyprocess 0.5.0` (`2025-09-12`) / `expectrl 0.9.0` (`2026-05-11`) — both pin stale **`nix ^0.26`**, designed for automation/Expect rather than TUI panes. Skip.

### 4.4 Terminal Emulation: `vt100`, `alacritty_terminal`, `wezterm-term`, & Alternatives

- **`vt100` `0.18.1`** (`2026-10-19`, ed `2024`, MSRV `1.85`, `MIT`) — **Recommended**
  - Sources: [crates.io/api/v1/crates/vt100](https://crates.io/api/v1/crates/vt100), [doy/vt100-rust/Cargo.toml](https://raw.githubusercontent.com/doy/vt100-rust/main/Cargo.toml), [doy/vt100-rust/CHANGELOG.md](https://raw.githubusercontent.com/doy/vt100-rust/main/CHANGELOG.md) (latest commit `2026-10-19`).
  - **Very lean:** Only `itoa ^1.0.18`, `unicode-width ^0.2.2`, `vte ^0.15.0` (optional `embedded-io ^0.7.1`). Zero C deps, zero `nix`/`libc`, trivial static musl linking.
  - **Notable `0.18.0`/`0.18.1` API additions:** `Screen::contents_formatted_basic`, `Callbacks::on_scroll` (streaming scrollback capture!), `Parser::set_size` (triggers `on_scroll` when rows push off scrollback), `Parser::DEFAULT_ROWS`/`DEFAULT_COLS` (`NonZeroU16`), `capture::basic_formatted_*` zero-alloc helpers.
  - **Important version warning:** Do **not** blindly combine `vt100 = "0.18.1"` with crates.io `tui-term = "0.3.4"` (see 4.5).
  - **Forks observed on crates.io:** `atuin-vt100 0.19.2` (`2026-10-22`, uses `atuin-vte`), `vt100-ctt 0.17.1` (`2026-02-07`, ties into `ratatui ^0.29` / `tui-term ^0.3.1`), `fnug-vt100 0.16.0` (`2026-09-27`, stale `vte ^0.11`, `unicode-width ^0.1`). Prefer upstream `vt100` unless a fork solves a verified gap.
- **`alacritty_terminal` `0.26.0`** (`2026-04-06`, ed `2024`, MSRV `1.85.0`, `Apache-2.0`)
  - Sources: [crates.io/api/v1/crates/alacritty_terminal](https://crates.io/api/v1/crates/alacritty_terminal), [github.com/alacritty/alacritty](https://github.com/alacritty/alacritty) (latest commit `2026-12-10`).
  - **Important musl nuance:** Unlike the GUI `alacritty` binary, the *headless* `alacritty_terminal` crate has **no** X11/Wayland/fontconfig/OpenGL dependencies! On Linux it uses `base64`, `bitflags`, `home`, `libc`, `log`, `parking_lot`, `polling`, `regex-automata`, `rustix ^1.0`, `rustix-openpty ^0.2`, **`signal-hook ^0.4.3`**, `unicode-width ^0.2`, `vte ^0.15`.
  - **Trade-off:** Heavier API & dependency graph than `vt100`, bundles its own PTY (`rustix-openpty`) and `signal-hook ^0.4.3` (whereas `crossterm 0.29` uses `signal-hook ^0.3.17`, causing duplicate major versions). Keep in reserve if `vt100` fails any real package-manager recording test (e.g., complex reflow/CSI).
- **`wezterm-term`** — **NOT on crates.io (`HTTP 404`)**
  - Sources: [crates.io/api/v1/crates/wezterm-term](https://crates.io/api/v1/crates/wezterm-term) (404), [wezterm/term/Cargo.toml](https://raw.githubusercontent.com/wezterm/wezterm/main/term/Cargo.toml) (`version = "0.1.0"`, ed `2018`, `MIT`).
  - Pulls `image`, `csscolorparser`, `finl_unicode`, `terminfo`, `humansize`, `ordered-float`, `url`, `wezterm-bidi`, `wezterm-cell`/`wezterm-surface` (with `use_image`), and `termwiz` (38 deps). Reject for rig v2.
- **`termwiz` `0.23.3`** (`2025-03-20`, ed `2018`, `MIT`) — 38 dependencies including `nix ^0.29`, `termios ^0.3`, `pest`/`pest_derive`, `fancy-regex`, `wezterm-bidi`. Overweight for an embedded terminal pane.
- **`vte` `0.15.0`** (`2025-02-02`, ed `2021`, MSRV `1.62.1`, `Apache-2.0 OR MIT`) — pure state-machine parser (no cell grid). Used transitively by `vt100` and `alacritty_terminal`.
- **`avt` `0.21.0`** (`2026-11-17`, ed `2024`, MSRV `1.86.0`, `Apache-2.0`, [asciinema/avt](https://github.com/asciinema/avt)) — actively maintained virtual terminal emulator with only **1** dependency (`unicode-width ^0.2`). Worth keeping as a backup option if `vt100` shows gaps.

### 4.5 Embedded Terminal Widget: `tui-term` & Alternatives

- **`tui-term` `0.3.4`** (`2026-04-07`, ed `2021`, MSRV `1.86.0` on crates.io, `MIT`)
  - Sources: [crates.io/api/v1/crates/tui-term](https://crates.io/api/v1/crates/tui-term), [a-kenji/tui-term `master/Cargo.toml`](https://raw.githubusercontent.com/a-kenji/tui-term/master/Cargo.toml) (latest commit `2026-12-07`, PR #390 `ke-update-vt100`).
  - **Ratatui compat:** **YES** — depends on `ratatui-core ^0.1.0` and `ratatui-widgets ^0.3.0` (`^0.1.1`/`^0.3.1` on `master`), cleanly matching `ratatui 0.30.2`.
  - **Critical `vt100` version mismatch:**
    - Published crates.io `tui-term 0.3.4` has `vt100 = { version = "^0.16.2", optional = true }` (`default = ["vt100"]`).
    - Unreleased GitHub `master` already bumped to `vt100 = { version = "0.18.1", optional = true }` and `rust-version = "1.88.0"` (still labeled `0.3.4`).
  - **Recommendation:** Either (a) write a tiny (~50–80 line) custom `Widget` painting `&vt100::Screen` cells directly into `ratatui::buffer::Buffer` using `vt100 0.18.1` (recommended — also lets us map terminal colors through `rig`'s `Theme` and avoid `tui-term`'s release lag), or (b) pin `vt100 = "0.16.2"` until `tui-term 0.3.5+`/`0.4.0` publishes on crates.io. Do not enable `tui-term`'s `unstable` feature (it pulls `portable-pty 0.9.0`).
- **`ansi-to-tui` `9.0.0`** (`2026-11-26`, ed `2024`, MSRV `1.88`, `MIT`, [ratatui/ansi-to-tui](https://github.com/ratatui/ansi-to-tui)) — official Ratatui-org crate targeting `ratatui-core ^0.1.2`. Useful only for *static* ANSI text (e.g., error tails), **never** for live interactive PTY streams with `\r` or cursor movement.

### 4.6 Fuzzy Search: `nucleo` & `nucleo-matcher`

- **`nucleo` `0.5.0`** (`2024-04-02`, ed `2021`, MSRV none declared, **`MPL-2.0`**)
- **`nucleo-matcher` `0.3.1`** (`2024-02-20`, ed `2021`, MSRV none declared, **`MPL-2.0`**)
  - Sources: [crates.io/api/v1/crates/nucleo](https://crates.io/api/v1/crates/nucleo), [crates.io/api/v1/crates/nucleo-matcher](https://crates.io/api/v1/crates/nucleo-matcher), [helix-editor/nucleo/README.md](https://raw.githubusercontent.com/helix-editor/nucleo/master/README.md) (latest commit `2026-06-22`).
  - **Why releases are from 2024:** Per upstream README, *"The `nucleo-matcher` crate is finished and ready for widespread use, breaking changes should be very rare"*, while *"The high level `nucleo` crate ... will likely see a few API changes in the future."* Not abandoned — just stable/mature matcher core (used in Helix).
  - **Deps & musl:** `nucleo-matcher` has only `memchr ^2.5` + optional `unicode-segmentation ^1.10`. `nucleo` adds `parking_lot ^0.12.1` (matches `crossterm`/`tokio`) and `rayon ^1.7.0`. 100% pure Rust.
  - **License flag:** Strictly **`MPL-2.0`** (weak file-level copyleft, NOT dual-licensed MIT/Apache-2.0). Must explicitly allow `MPL-2.0` in `deny.toml`, and preserve license notices / publish modifications to `nucleo` files if ever forked.

### 4.7 Animations & Spinners: `tachyonfx`, `throbber-widgets-tui`

- **`tachyonfx` `0.25.3`** (`2026-12-05`, ed `2021`, MSRV none declared, `MIT`, [ratatui/tachyonfx](https://github.com/ratatui/tachyonfx))
  - Depends on `ratatui-core ^0.1.2`, `bon ^3.10`, `compact_str ^0.10`, `micromath ^2.1`, `thiserror ^2`, `unicode-width ^0.2.2`, opt `anpa`, `web-time`. Compatible with `ratatui 0.30.2`, pure Rust, musl-clean.
  - Note: `compact_str ^0.10` alongside `ratatui-core`'s `compact_str ^0.9` introduces two minor versions of `compact_str` (harmless for correctness, minor compile-time note). Only run effects when active and gate on `!state.reduced_motion` to keep idle CPU ~0%.
- **`throbber-widgets-tui` `0.11.1`** (`2026-06-19`, ed `2021`, MSRV `1.88.0`, **`Zlib`**, [arkbig/throbber-widgets-tui](https://github.com/arkbig/throbber-widgets-tui))
  - Depends on `ratatui ^0.30` (`default-features = false`) + optional `rand ^0.9.2`. Compatible with `ratatui 0.30.2`, pure Rust.
  - **License flag:** `Zlib` (permissive, OSI-approved) — must add `"Zlib"` to `deny.toml` allowlist. Leave optional `rand` feature disabled.

### 4.8 Text Input: `tui-input`, `tui-textarea`, & Forks

- **`tui-input` `0.15.6`** (`2026-12-11`, ed `2021`, MSRV none declared, `MIT`, [sayanarijit/tui-input](https://github.com/sayanarijit/tui-input), latest commit `2026-12-15`)
  - Actively maintained! Depends on `unicode-segmentation ^1.14`, `unicode-width ^0.2.3`, optional `ratatui ^0.30.2` (`default = ["ratatui-crossterm"]`), `crossterm ^0.29.0`, `serde ^1.0.230`. Clean fit for single-line search bar and `CONFIRM` prompt.
- **`tui-textarea` `0.7.0`** (`2024-10-22`, ed `2021`, MSRV `1.56.1`, `MIT`, [rhysd/tui-textarea](https://github.com/rhysd/tui-textarea), latest commit `2024-12-01`)
  - **Stalled & INCOMPATIBLE with `ratatui 0.30.2`** (targets `ratatui? ^0.29.0`, `crossterm? ^0.28`, `termwiz? ^0.22`, `tui? ^0.19`). No RustSec advisory exists, but it blocks `ratatui 0.30`. **Replace.**
- **`ratatui-textarea` `0.9.5`** (`2026-11-28`, ed `2024`, MSRV `1.86.0`, `MIT`, [ratatui/ratatui-textarea](https://github.com/ratatui/ratatui-textarea))
  - Official Ratatui-organization fork of `tui-textarea`. Depends on `ratatui-core ^0.1.1`, `ratatui-widgets ^0.3.1`, optional `ratatui-crossterm ^0.1.1`, `regex`, `serde`.
  - **Recommendation:** Only pull `ratatui-textarea` if rig actually needs a multi-line editor; for single-line inputs, `tui-input 0.15.6` is smaller and actively updated.
- Other maintained Ratatui input alternatives checked: `edtui 0.11.11` (`2026-12-06`, vim modal editor, `ratatui-core ^0.1`/`ratatui-widgets ^0.3`), `rat-text 3.2.0` (`2026-11-29`, 20 deps + non-SPDX slash license `MIT/Apache-2.0`).

### 4.9 CLI: `clap`

- **`clap` `4.6.10`** (`2026-11-24`, ed `2024`, MSRV `1.85`, `MIT OR Apache-2.0`, [clap-rs/clap](https://github.com/clap-rs/clap))
  - `clap_builder =4.6.10`, optional `clap_derive =4.6.9`. Pure Rust, musl-clean. No notable breaking changes from `4.5.x` (`derive` API unchanged). Pair with `clap_complete` if shell completions are needed later.

### 4.10 Config & XDG: `serde`, `toml`, `directories`, `xdg`, `etcetera`

- **`serde` `1.0.230`** (`2026-12-08`, ed `2021`, MSRV `1.71`, `MIT OR Apache-2.0`, [serde-rs/serde](https://github.com/serde-rs/serde))
  - Note: modern `serde` separates `serde_core =1.0.230` (compile-time win) + optional `serde_derive ^1`. Pure Rust, musl-clean.
- **`toml` `1.2.3+spec-1.1.0`** (`2026-11-25`, ed `2024`, MSRV `1.85`, `MIT OR Apache-2.0`, [toml-rs/toml](https://github.com/toml-rs/toml))
  - Implements **TOML v1.1.0** (`+spec-1.1.0` build metadata in version string). Deps: `serde_spanned`, `toml_datetime`, optional `serde_core`, `toml_parser`, `toml_writer`, `winnow ^1.0`. Pure Rust, musl-clean.
- **`directories` `6.0.0`** (`2025-01-12`, `MIT OR Apache-2.0`, [soc/directories-rs](https://github.com/soc/directories-rs))
  - Latest commit `2025-01-12` (low-churn / complete). Uses `dirs-sys ^0.5.0` (Linux dep: `libc` only — musl-clean).
  - Historical RustSec note: `RUSTSEC-2020-0054` ("unmaintained") was **withdrawn on `2021-04-19`**; `directories-next 2.0.0` (`2020-10-22`) is abandoned — do **not** use `directories-next`.
  - Note: sister crate `dirs` moved to Codeberg (`dirs 7.0.0`, `2026-09-05`, `https://codeberg.org/dirs/dirs-rs`).
- **`xdg` `3.0.0`** (`2025-05-04`, ed `2021`, MSRV `1.60.0`, `Apache-2.0 OR MIT`, [whitequark/rust-xdg](https://github.com/whitequark/rust-xdg), latest commit `2026-11-27`)
  - **0 required dependencies** (optional `serde`). Unix/Linux only — a very clean fit for rig v2.
  - **Breaking changes vs. `2.x`:** `BaseDirectories::with_prefix(...)` is now **infallible** (returns `BaseDirectories`, not `Result`), and lookup helpers like `get_config_file()` return **`Option<PathBuf>`** (None if `$HOME` cannot be determined) instead of `PathBuf`.
- **`etcetera` `0.11.0`** (`2025-10-28`, ed `2024`, MSRV `1.87.0`, `MIT OR Apache-2.0`, [lunacookies/etcetera](https://github.com/lunacookies/etcetera), latest commit `2026-11-14`)
  - 0 Unix runtime dependencies (`cfg-if` + Windows-only `windows-sys`). Offers explicit strategy selection (`Xdg` vs native) if cross-platform support is later wanted.

### 4.11 Cache & Serialization: `rkyv`, `bincode`, `postcard`, `memmap2`, & Alternatives

- **`bincode` `3.0.0`** (`2025-12-16`, ed `2021`, MSRV `1.85.0`, `MIT`, [git.sr.ht/~stygianentity/bincode/blob/v3.0/README.md](https://git.sr.ht/~stygianentity/bincode/blob/v3.0/README.md)) — **DO NOT USE (Replace)**
  - **Advisory:** [`RUSTSEC-2025-0141`](https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/bincode/RUSTSEC-2025-0141.md) (`date = "2025-12-16"`, `informational = "unmaintained"`, `patched = []`).
  - **Source verification:** `bincode 3.0.0` `src/lib.rs` at [git.sr.ht/~stygianentity/bincode/blob/v3.0/src/lib.rs](https://git.sr.ht/~stygianentity/bincode/blob/v3.0/src/lib.rs) is a single line: `compile_error!("https://xkcd.com/2347/");`. Maintainers ceased development permanently after a doxxing/harassment incident; `1.3.3` is considered complete by the team but remains unmaintained.
  - **Unofficial fork note:** `bincode_next 3.2.1` (`2026-12-09`, MSRV `1.90.0`, `MIT or Apache-2.0`, `Apich-Organization/bincode`) exists, but rig v2 has no legacy `bincode` wire format to preserve — prefer primary ecosystem crates below.
- **`rkyv` `0.8.18`** (`2026-08-05`, ed `2021`, MSRV `1.81`, `MIT`, [rkyv/rkyv](https://github.com/rkyv/rkyv), latest commit `2026-09-25`)
  - **Five 2026 RustSec advisories — ALL patched by `>= 0.8.17` (pin `>= 0.8.18`):**
    - [`RUSTSEC-2026-0001`](https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/rkyv/RUSTSEC-2026-0001.md): null-ptr UB in `Rc`/`Arc` `SharedPointer::alloc` on OOM (patched `>= 0.8.13`, `>= 0.7.46`).
    - [`RUSTSEC-2026-0122`](https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/rkyv/RUSTSEC-2026-0122.md) (`GHSA-vfvv-c25p-m7mm`): panic-safety UAF in `InlineVec::clear`/`SerVec::clear` (patched `>= 0.8.16`).
    - [`RUSTSEC-2026-0233`](https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/rkyv/RUSTSEC-2026-0233.md): crafted archives heap UAF in `ArchivedString::deserialize` (patched `>= 0.8.17`).
    - [`RUSTSEC-2026-0234`](https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/rkyv/RUSTSEC-2026-0234.md): `ArchivedHashTable` OOB read validation bypass (patched `>= 0.8.17`).
    - [`RUSTSEC-2026-0235`](https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/rkyv/RUSTSEC-2026-0235.md): `Rc`/`Arc` slice-length validation bypass missing pointer metadata (patched `>= 0.8.17`).
  - **Breaking changes vs. `0.7.x`:** Error handling moved to **`rancor`** (`rkyv::to_bytes::<Error>(&v)`, `rkyv::access::<ArchivedT, Error>(&bytes)`), attributes unified under **`#[rkyv(...)]`** (replaces `#[archive(...)]`), `archived_root` -> `access` (validated via `bytecheck`) / `access_unchecked` (unsafe). Wire format incompatible with `0.7`.
  - **Operational caveats:** Always keep `bytecheck` enabled and validate caches on load; include a magic header + schema version + endian/arch check so upgrades cleanly rebuild the cache instead of misreading bytes. (Also note: `rkyv` does not guarantee alignment on unaligned buffers — `mmap` pages are page-aligned, or use `rkyv::util::AlignedVec` when copying.)
- **`postcard` `1.2.0`** (`2026-11-21`, ed `2021`, MSRV `1.88`, `MIT OR Apache-2.0`, [jamesmunns/postcard](https://github.com/jamesmunns/postcard), latest commit `2026-12-15`)
  - Note prerelease **`2.0.0-rc.5`** (`2026-12-13`) is active! Uses `serde`, `cobs`, varint encoding (compact, `no_std`, pure Rust). Good for small non-mmap persisted snapshots/IPC.
- **`wincode` `0.6.3`** (`2026-10-13`, ed `2024`, MSRV `1.89.0`, `Apache-2.0`, [anza-xyz/wincode](https://github.com/anza-xyz/wincode)) — bincode-wire-compatible replacement recommended in `bincode`'s README & `RUSTSEC-2025-0141`. Unnecessary unless bincode format compatibility is required.
- **`bitcode` `0.6.9`** (`2025-12-18`, ed `2021`, MSRV `1.70`, `MIT OR Apache-2.0`) — smallest payloads, explicitly unstable across versions.
- **`memmap2` `0.9.12`** (`2026-10-21`, ed `2021`, MSRV `1.65`, `MIT OR Apache-2.0`, [RazrFalcon/memmap2-rs](https://github.com/RazrFalcon/memmap2-rs))
  - Advisory: [`RUSTSEC-2026-0186`](https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/memmap2/RUSTSEC-2026-0186.md) (unchecked offset/len in `advise_range`, `unchecked_advise_range`, `flush[_async]_range`; patched **`>= 0.9.11`**).
  - Pure `libc` dep (musl-clean). Reminder: `Mmap::map` is `unsafe` because concurrent truncation/modification of the mapped file causes `SIGBUS`/UB; write cache files atomically via temp file + `rename` and never truncate in place.

### 4.12 Errors & Logging: `thiserror`, `color-eyre`, `tracing*`

- **`thiserror` `2.0.21`** (`2026-09-23`, ed `2021`, MSRV `1.77`, `MIT OR Apache-2.0`, [dtolnay/thiserror](https://github.com/dtolnay/thiserror))
  - Breaking changes vs. `1.x`: `no_std` support (`default-features = false`); caller crate must directly depend on `thiserror`; cannot mix `{0}` positional + extra positional args; `{r#type}` raw-ident syntax removed in favor of `{type}`; inferred trait-bound changes when shadowed by named args. Use in library crates (`core`, `backends`, `exec`).
- **`color-eyre` `0.6.5`** (`2025-05-30`, ed `2018`, MSRV `1.65.0`, `MIT OR Apache-2.0`, [eyre-rs/eyre](https://github.com/eyre-rs/eyre), latest commit `2026-12-16`)
  - Active upstream (including color-support detection PR #238 merged `2026-12-16`). Deps: `backtrace ^0.3.59` (`addr2line`, `gimli`, `object`, `libc`), `eyre ^0.6`, `indenter`, `once_cell`, `owo-colors ^4`, optional `color-spantrace`/`tracing-error`. Musl-clean.
  - Note: in TUI mode, **never** print directly to stdout/stderr before restoring the terminal! Chain the panic hook carefully (restore terminal first, then invoke `color-eyre`'s hook or log panic to file). See Section 6 for `panic = "abort"` and `strip = true` interactions.
- **`tracing` `0.1.45`** (`2026-12-14`, ed `2018`, MSRV `1.71.0`, `MIT`) — historical `RUSTSEC-2023-0078` patched `>= 0.1.40`.
- **`tracing-subscriber` `0.3.24`** (`2026-12-14`, ed `2018`, MSRV `1.71.0`, `MIT`) — **`RUSTSEC-2025-0055`** (`CVE-2025-58160`, `GHSA-xwfj-jgwm-7wp5`: ANSI escape injection in logs; patched **`>= 0.3.20`**). Always pin `>= 0.3.24`!
- **`tracing-appender` `0.2.6`** (`2026-12-15`, ed `2018`, MSRV `1.63.0`, `MIT`) — deps: `crossbeam-channel`, `symlink`, `thiserror ^2`, `time ^0.3.2`, `tracing-subscriber ^0.3.18`. Note: `non_blocking` drops buffered logs if `WorkerGuard` is dropped early; keep the guard alive in `main()`.

### 4.13 Tests & Benchmarks: `insta`, `proptest`, `criterion`

All three are dev-dependencies (do not affect release musl linking):
- **`insta` `1.49.0`** (`2026-10-03`, ed `2021`, MSRV `1.66.0`, `Apache-2.0`, [mitsuhiko/insta](https://github.com/mitsuhiko/insta)) — pairs cleanly with `ratatui`'s `TestBackend`.
- **`proptest` `1.12.0`** (`2026-10-10`, ed `2021`, MSRV `1.88`, `MIT OR Apache-2.0`, [proptest-rs/proptest](https://github.com/proptest-rs/proptest)) — note `rand ^0.10`.
- **`criterion` `0.8.2`** (`2026-02-04`, ed `2021`, MSRV `1.86`, `Apache-2.0 OR MIT`, [criterion-rs/criterion.rs](https://github.com/criterion-rs/criterion.rs)) — disable `plotters` default feature if not generating HTML plots to trim compile time.

### 4.14 Syscalls: `rustix`, `nix`

- **`rustix` `1.1.6`** (`2026-10-27`, ed `2021`, MSRV `1.65`, `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT`, [bytecodealliance/rustix](https://github.com/bytecodealliance/rustix), latest commit `2026-11-30`)
  - **Advisory:** [`RUSTSEC-2026-0486`](https://raw.githubusercontent.com/rustsec/advisory-db/main/crates/rustix/RUSTSEC-2026-0486.md) (`GHSA-jh2m-fhpj-3vr7`): xattr functions marked unwritten bytes initialized on zero-length `Buffer`; patched **`>= 1.1.6`** (also added `*_query` helpers).
  - Uses `linux-raw-sys ^0.12` directly via raw Linux syscalls on `x86_64` and `aarch64` (with optional `libc` backend) — ideal for static `musl`. Already pulled transitively by `crossterm 0.29` and `pty-process 0.5.4`.
- **`nix` `0.31.4`** (`2026-11-17`, ed `2021`, MSRV `1.69`, `MIT`, [nix-rust/nix](https://github.com/nix-rust/nix)) — historical `RUSTSEC-2021-0119` (`CVE-2021-45707`, `getgrouplist`) patched `>= 0.23.0`. Depends on `libc ^0.2.186`. Prefer `rustix` in rig v2 so we avoid duplicate `nix` versions (`0.28` vs `0.31`).

### 4.15 Secrets & Parallelism: `secrecy`, `zeroize`, `rayon`

- **`secrecy` `0.10.3`** (`2024-10-09`, ed `2021`, MSRV `1.60`, `Apache-2.0 OR MIT`, [iqlusioninc/crates/secrecy](https://github.com/iqlusioninc/crates/tree/main/secrecy)) — monorepo active through `2026-12-06` (`main` already updated to edition `2024`, MSRV `1.85`). Thin wrapper around `zeroize ^1.6` (`SecretBox<T>`, `ExposeSecret`). Note `0.10` renamed `Secret<T>` -> `SecretBox<T>` (and `SecretString = SecretBox<str>`).
- **`zeroize` `1.9.2`** (`2026-11-17`, ed `2024`, MSRV `1.85`, `Apache-2.0 OR MIT`, [RustCrypto/utils](https://github.com/RustCrypto/utils)) — pure Rust, musl-clean.
- **`rayon` `1.12.0`** (`2026-04-14`, ed `2021`, MSRV `1.80`, `MIT OR Apache-2.0`, [rayon-rs/rayon](https://github.com/rayon-rs/rayon), latest commit `2026-10-27`) — pure Rust (`either`, `rayon-core ^1.13`), musl-clean. Also already pulled by `nucleo`.

### 4.16 Async Traits: `async-trait` vs. Native AFIT/RPITIT & `dyn Backend`

- **`async-trait` `0.1.92`** (`2026-08-08`, ed `2021`, MSRV `1.71`, `MIT OR Apache-2.0`, [dtolnay/async-trait](https://github.com/dtolnay/async-trait)) — proc-macro only (`proc-macro2`, `quote`, `syn ^3`), zero runtime dependencies.
- **Native `async fn` in traits (AFIT) & RPITIT (`trait-variant 0.1.3`, `2026-07-22`) vs. `dyn Backend`:**
  - Native AFIT (stable since Rust 1.75) desugars to return-position `impl Future`, which makes every implementor return a distinct unnameable future type. **Therefore traits with native `async fn` remain NOT dyn-compatible (error `E0038`)** on stable Rust (native `async_fn_in_dyn_trait` remains unstable).
  - For **`rig`'s `Backend` trait**:
    - If rig selects backends at runtime via **`Box<dyn Backend>` / `Arc<dyn Backend>`**, use **`#[async_trait]`** (heap-allocates one `Box<dyn Future>` per call — completely negligible for package-manager operations that take milliseconds to minutes!) OR return explicit `BoxFuture<'_, ...>` manually.
    - If rig uses a **closed `enum BackendKind` dispatch** (likely cleaner and simpler for 3–5 backends: `Pacman`, `Apt`, `Dnf`, etc.!) or static generics, **skip `async-trait` entirely** and use native `async fn` (or `trait-variant::make(Send)` when `Send` bounds are required for `tokio::spawn`).

### 4.17 Notable Ratatui Companion Crates Checked

- `ratatui-image 12.0.0` (`2026-12-04`, `13.0.0-rc.2` `2026-12-15`, `MIT`, pulls `image`/`flate2`/`icy_sixel`/`rustix ^0.38`!) — not needed for rig v2 (and pulls stale `rustix ^0.38`!).
- `tui-big-text 0.8.10` (`2026-09-24`, `MIT OR Apache-2.0`, `ratatui-core ^0.1`/`ratatui-widgets ^0.3`) — optional decorative banners only.
- `ratatui-interact 0.5.4` (`2026-11-04`, `MIT`, `ratatui ^0.30`) — third-party widget collection; unnecessary unless a specific widget is needed.
- `ratatui-calendar 0.0.0` (`2026-06-11`, `0` deps) — reserved placeholder crate for the upcoming `ratatui 0.31` split.

### 4.18 Security & Policy Tooling: `cargo-deny`, `cargo-audit`

- **`cargo-deny` `0.22.3`** (`2026-12-03`, ed `2024`, MSRV **`1.95.0`**, `MIT OR Apache-2.0`, [EmbarkStudios/cargo-deny](https://github.com/EmbarkStudios/cargo-deny)) — covers advisories, licenses, bans (duplicate crates), and sources in one tool. Note it depends on `ring ^0.17` when building `cargo-deny` itself (does not affect `rig`). Host `rustc 1.100.1` meets MSRV `1.95.0`.
- **`cargo-audit` `0.23.0`** (`2026-11-10`, ed `2024`, MSRV `1.88`, `MIT OR Apache-2.0`, [rustsec/rustsec](https://github.com/rustsec/rustsec)) — focused RustSec scanner; can flag `RUSTSEC-2025-0141` (`bincode`) etc. in CI.
- **Neither tool is currently installed locally.** Install via `cargo install cargo-deny --locked` (and optionally `cargo-audit --locked`) when setting up CI / Phase M0.
- **Required `deny.toml` license allowlist** (if adopting the recommended set): `MIT`, `Apache-2.0`, `Apache-2.0 WITH LLVM-exception`, `BSD-2-Clause` (check transitives like `serial2`), **`Zlib`** (`throbber-widgets-tui`), **`MPL-2.0`** (`nucleo`/`nucleo-matcher`).

---

## 5. Rust Edition Recommendation: `2021` vs. `2024`

With **`rustc 1.100.1`** installed and nearly every core crate in the recommended stack (`ratatui 0.30.2`, `vt100 0.18.1`, `pty-process 0.5.4`, `ratatui-textarea 0.9.5`, `clap 4.6.10`, `toml 1.2.3`, `zeroize 1.9.2`, `etcetera 0.11.0`, `cargo-deny 0.22.3`, `cargo-audit 0.23.0`) already on **edition `2024`** and/or MSRV `1.85–1.88`, **use `edition = "2024"`** (and set `rust-version = "1.88"` or higher in workspace `Cargo.toml`, matching `ratatui 0.30.2`, `postcard 1.2.0`, `throbber-widgets-tui 0.11.1`, `proptest 1.12.0`).

Key edition `2024` rules to keep in mind ([Rust 2024 Edition Guide](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)):
- **`std::env::set_var` and `std::env::remove_var` are `unsafe`** (thread-unsafety on Unix). Prefer `Command::env(...)` on spawned package managers rather than mutating rig's own process environment!
- **`unsafe_op_in_unsafe_fn` warns by default** — explicit `unsafe { ... }` blocks required inside `unsafe fn`.
- **`gen` is a reserved keyword** (use `r#gen` or rename identifiers).
- Note on `rustc 1.100`: `1.100.0` shipped `2026-11-12` (stabilized never type `!`), `1.100.1` shipped `2026-11-27` (iterator-inference regression fix); workspace MSRV doesn't need to be `1.100`, keeping `rust-version = "1.88"` (matching `ratatui 0.30.2`) keeps distro-packaged toolchains happy.

---

## 6. Release Profile Notes (`lto`, `codegen-units`, `panic = "abort"`, `strip`)

Per [Cargo Reference — Profiles](https://doc.rust-lang.org/cargo/reference/profiles.html):

```toml
[profile.release]
lto = "fat"
codegen-units = 1
panic = "abort"
strip = true # or "debuginfo" if retaining symbol names for crash reports
```

Key interactions to account for:
1. **`panic = "abort"` vs. `Drop` & terminal restoration (CRITICAL):** Under `panic = "abort"`, the stack **does not unwind**, so **`Drop` guards do NOT run on panic**! However, Rust's panic hook (`std::panic::set_hook`) **does** run before the process aborts. Therefore, rig **must** restore raw mode / alternate screen / mouse capture inside a custom panic hook (chained before `color-eyre`'s hook), never rely on `impl Drop` alone.
2. **`panic = "abort"` vs. `color-eyre`:** `color_eyre::install()` registers a panic hook that executes prior to aborting, so formatted reports still print (after terminal restoration!). Note: if printing to stderr in a TUI, restore the terminal *first*, or write the crash report to the log file as well.
3. **`strip = true` vs. `color-eyre` backtraces:** Full `strip = true` removes symbol tables and debug info, leaving backtraces with raw hex addresses instead of function names/line numbers on `musl` (and glibc). If readable release backtraces matter, choose `strip = "debuginfo"` (retains function names) or ship debuginfo separately (`split-debuginfo` / artifact symbols).
4. **`panic = "abort"` vs. tests, benches, build scripts, and proc-macros:** Per Cargo's profile reference verbatim: *"Tests, benchmarks, build scripts, and proc macros ignore the panic setting. The rustc test harness currently requires unwind behavior. ... Additionally, when using the abort strategy and building a test, all of the dependencies will also be forced to build with the unwind strategy."* Consequence: `cargo test --release` still works cleanly, and proc-macros are unaffected, **but** building `--release` tests compiles dependencies a second time with unwind (slower CI if you run both `cargo build --release` and `cargo test --release`).
5. **`lto = "fat"` + `codegen-units = 1`:** Significant binary-size and optimization wins for a single static binary, at the cost of slower release link times. Keep `dev` profile default (`lto = false`, `panic = "unwind"`). Consider a `[profile.release-fast]` or CI-only `lto = "fat"` if local release iterations feel slow.

---

## 7. Recommended Initial Stack (Summary)

| Layer | Choice | Floor Version |
| --- | --- | --- |
| TUI framework & backend | `ratatui` (+ `ratatui-core`/`ratatui-widgets` in sub-crates) + `crossterm` | `ratatui = "0.30.2"`, `crossterm = "0.29.0"` |
| Async runtime | `tokio` (minimal features) | `1.54.2` |
| PTY (Linux-only) | `pty-process` (with `async` feature only if desired) | `0.5.4` |
| VT emulation | `vt100` + custom ~60-line `ratatui::Widget` (avoid `tui-term` `0.3.4` until `vt100 0.18` publishes) | `0.18.1` |
| Fuzzy search | `nucleo` / `nucleo-matcher` *(allow `MPL-2.0`)* | `0.5.0` / `0.3.1` |
| Input / spinner / anim | `tui-input`, `throbber-widgets-tui` *(allow `Zlib`)*, optional `tachyonfx` | `0.15.6`, `0.11.1`, `0.25.3` |
| CLI & config | `clap`, `serde`, `toml`, `xdg` (Linux) or `etcetera` | `4.6.10`, `1.0.230`, `1.2.3`, `3.0.0` |
| Cache | `rkyv` (with `bytecheck`) + `memmap2` (atomic write+rename); `postcard` for small blobs | `0.8.18`, `0.9.12`, `1.2.0` |
| Errors & logging | `thiserror`, `color-eyre`, `tracing`, `tracing-subscriber`, `tracing-appender` | `2.0.21`, `0.6.5`, `0.1.45`, `0.3.24`, `0.2.6` |
| Syscalls / secrets / par | `rustix`, `secrecy` + `zeroize`, `rayon`, optional `async-trait` (only if `dyn Backend`) | `1.1.6`, `0.10.3` / `1.9.2`, `1.12.0`, `0.1.92` |
| Testing & benches | `insta`, `proptest`, `criterion` | `1.49.0`, `1.12.0`, `0.8.2` |
| CI gates | `cargo-deny`, `cargo-audit` (to be installed) | `0.22.3`, `0.23.0` |

*Do NOT pull:* `bincode` (`RUSTSEC-2025-0141`, compile-error stub), `tui-textarea` (stalled, incompatible with `ratatui 0.30`), `wezterm-term` (not on crates.io, GUI-heavy), `directories-next` (abandoned 2020), `ptyprocess` (stale `nix ^0.26`).
