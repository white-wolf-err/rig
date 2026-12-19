# Phase R3 Research: Architecture, Terminal Emulation, and Progress Interfaces

**Date:** 2026-12-19  
**Scope:** Primary-source investigation for rig v2 (`rig-rs`) covering package-manager frontend architectures, mature Rust TUI architectures, terminal emulation & PTY embedding in Rust, machine-readable progress interfaces (APT, pacman/libalpm, DNF4/DNF5/libdnf5, RPM, zypper, apk), privilege-escalation/lock handling, and contradictions/refinements vs. the initial brief.  
**Host verification context:** CachyOS Linux (`pacman 7.1.0.r9.g54d9411-6`, `libalpm 16.0.1`, `paru 2.2.1-1`, `yay 13.1.0-2`, local `/usr/include/alpm.h`, `man pacman`, `man pacman.conf`, `man alpm-hooks`, `man sudo`, `man sudoers`). Non-host tools verified via upstream repositories, raw source files, crates.io API, and official documentation.

---

## 1. Package-Manager Frontends & Wrappers

### 1.1 Architectural Survey of Existing Frontends

| Tool | Language | License | Primary Backend Strategy | Privilege / Subprocess Boundary | Primary Source |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`paru` `2.2.1`** | Rust (`edition = "2024"`) | GPL-3.0 | **Hybrid**: links `libalpm` via `alpm = "5.0.2"`, `alpm-utils = "5.0.0"`, `pacmanconf = "3.1.0"` for DB queries, deps, and AUR resolution; executes `pacman` and `makepkg` subprocesses via `src/exec.rs` (`command_status` / `command_output`) for transactions and builds. | Unprivileged queries/builds; `pacman` executed with configured sudo wrapper; signal flags (`SIGTERM`/`SIGINT`/`SIGQUIT`) temporarily suppressed in parent while child runs (`src/exec.rs`). | [`Cargo.toml`](https://raw.githubusercontent.com/Morganamilo/paru/master/Cargo.toml), [`src/exec.rs`](https://raw.githubusercontent.com/Morganamilo/paru/master/src/exec.rs) |
| **`yay` `v13` (`next`)** | Go (`go 1.27`) | GPL-3.0 (repo) | **Hybrid (no CGo in v13)**: migrated from `go-alpm` to [`Jguer/dyalpm v0.2.0`](https://github.com/Jguer/dyalpm), which loads `libalpm.so.16` (fallback `libalpm.so`) at runtime via `ebitengine/purego v0.11.3` (no CGo). Uses `Jguer/aur`, `go-pacmanconf`, `go-srcinfo`; delegates builds/installs to `makepkg`/`pacman`. | Unprivileged DB inspection & AUR RPC; delegates privileged transactions to `pacman`. | [`go.mod`](https://raw.githubusercontent.com/Jguer/yay/next/go.mod), [`dyalpm README`](https://raw.githubusercontent.com/Jguer/dyalpm/main/README.md) |
| **`nala` `0.18.6`** | Rust (`edition = "2024"`) *(Python era archived under `legacy/python`)* | GPL-3.0-only | **Native library**: active Rust rewrite links `libapt-pkg` via `rust-apt` (`>=0.11.3, <0.13`, C++ FFI) with `tokio = "1.53.1"`. Original Python version used `python-apt` + PTY/`pexpect` around `dpkg`. | Retains APT package semantics via `libapt-pkg`; `dpkg` remains the low-level unpack/configure subprocess. | [`Cargo.toml`](https://raw.githubusercontent.com/volitank/nala/main/Cargo.toml), [`README.md`](https://gitlab.com/volian/nala/-/raw/main/README.md) |
| **`topgrade` `18.0.0`** | Rust (`edition = "2024"`) | GPL-3.0-or-later | **Pure CLI wrapper**: modular step registry executing host package managers and tools as child subprocesses via an execution context (`which`, `clap`, `serde`, `toml`). No native PM libraries. | Invokes system privilege escalator (`sudo`/`doas`/etc.) per step as configured; streams child output directly. | [`Cargo.toml`](https://raw.githubusercontent.com/topgrade-rs/topgrade/main/Cargo.toml), [repo](https://github.com/topgrade-rs/topgrade) |
| **`pacseek`** | Go (`go 1.25.0`) | MIT *(not re-verified from LICENSE file)* | **Hybrid TUI**: `rivo/tview` + `gdamore/tcell/v2` TUI; links `libalpm` via `Jguer/go-alpm/v2 v2.3.1` (CGo) + `go-pacmanconf` + AUR RPC; fuzzy filtering via `lithammer/fuzzysearch`. Delegates installs/removals/upgrades to configured external CLI/helper command. | TUI runs unprivileged; hands off execution to external `pacman`/`paru`/`yay` command. | [`go.mod`](https://raw.githubusercontent.com/moson-mo/pacseek/main/go.mod), [repo](https://github.com/moson-mo/pacseek) |
| **`pamac`** | Vala / GTK4 / GTK3 / CLI | GPL *(not re-verified from LICENSE file)* | **Library + privileged daemon**: frontends (`pamac-manager`, `pamac-cli`, tray) sit on [`libpamac`](https://github.com/manjaro/libpamac) (`>= 12.0`), which wraps `libalpm` plus optional AUR, AppStream, Flatpak, and Snap support. | Privileged transactions run in a system daemon authorized via **Polkit** over D-Bus; UI stays unprivileged. *(Note: `gitlab.manjaro.org` returned HTTP 502; GitHub mirror READMEs returned HTTP 200.)* | [`pamac README`](https://raw.githubusercontent.com/manjaro/pamac/master/README.md), [`libpamac README`](https://raw.githubusercontent.com/manjaro/libpamac/master/README.md) |
| **`aptitude`** | C++ | GPL *(not re-verified from LICENSE file)* | **Native library**: links `libapt-pkg` directly and renders its TUI using `cwidget` / `ncurses`. | Runs `dpkg` as child process via `libapt-pkg`. | [Salsa repo](https://salsa.debian.org/apt-team/aptitude) |
| **`dnf5` / `libdnf5`** | C++ | LGPL-2.1-or-later (`libdnf5`) | **Unified C++ library + CLI + D-Bus daemon**: `libdnf5` owns repo/solv/transaction logic; `dnf5` is the C++ CLI; `dnf5daemon-server` exposes typed D-Bus interfaces (`org.rpm.dnf.v0.*`); SWIG generates Python/Perl/Ruby bindings under `bindings/`. **No `libdnf5`/`dnf5` crates exist on crates.io** (HTTP 404). | `dnf5daemon-server` isolates privileged transactions behind D-Bus/Polkit so unprivileged UI clients avoid running as root. | [`dnf5` repo](https://github.com/rpm-software-management/dnf5), [`dbus.hpp`](https://raw.githubusercontent.com/rpm-software-management/dnf5/main/dnf5daemon-server/dbus.hpp) |

### 1.2 Local Host Verification (Arch/CachyOS)

From `pacman -Qi pacman paru yay`:
- `pacman 7.1.0.r9.g54d9411-6` depends on `curl`, `gpgme`, `libarchive`, `openssl`, `gettext`, `systemd`, `libmakepkg-dropins`.
- `paru 2.2.1-1` depends on `git`, `openssl`, `pacman`, **`libalpm.so>=14`**.
- `yay 13.1.0-2` depends on `pacman>6.1`, `git` (runtime `dlopen` via `dyalpm`/`purego`, no hard `libalpm.so` ELF dependency listed in `Depends On`).

### 1.3 Trade-Offs: Wrapping CLIs in a PTY vs. Linking Native Libraries Directly

| Dimension | CLI Wrapped in a PTY (Recommended Core) | Direct Native Libraries (`alpm`, `rust-apt`, `libdnf5`) | D-Bus Daemon (`dnf5daemon-server`, `pamac-daemon`) |
| :--- | :--- | :--- | :--- |
| **Static `musl` linking** | **Clean.** Zero C/C++ PM library linkage; pure Rust binary compiles statically for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`. | **Severe friction.** `libalpm` pulls `curl`, `gpgme`, `libarchive`, `openssl`; `alpm-sys` (`5.0.1`) runs `pkg-config` requiring `libalpm >= 16.0.0` even when `static` feature is enabled ([`build.rs`](https://raw.githubusercontent.com/archlinux/alpm.rs/master/alpm-sys/build.rs)). `libapt-pkg` is C++ with no portable musl static archive. `libdnf5` has no Rust crate on crates.io (C++ + `libsolv` + `rpm`). | **Clean.** Rust speaks D-Bus over Unix socket using pure-Rust [`zbus`](https://crates.io/crates/zbus) (`6.7.0`, MIT, 2026-12-17). |
| **Privilege boundary** | **Strong.** TUI runs unprivileged; only the transaction subprocess escalates (`sudo`/`doas`/helper). | **Weak by default.** Running transactions via `libalpm`/`libapt-pkg`/`libdnf5` requires the linking process (or a separate custom root helper binary) to hold root. | **Strong.** Root stays in the distro-maintained daemon, gated by Polkit. |
| **ABI stability across rolling releases** | **High.** CLI flags and config formats evolve far slower than C/C++ SONAMEs. One binary runs across Arch/CachyOS/Debian/Ubuntu/Fedora versions. | **Fragile.** Major `libalpm` bumps (e.g., v14 -> v15 -> v16) break dynamically linked binaries and block compilation until `alpm.rs` updates (`atleast_version("16.0.0")`). This pain motivated `yay` v13's move to `dyalpm`/`purego`. | **High.** Versioned D-Bus API (`org.rpm.dnf.v0.*`), though daemon availability varies by distro/setup. |
| **Upstream behaviour parity** | **Exact.** Hooks (`alpm-hooks`), `pacman.conf` sandboxing (`DownloadUser`, `DisableSandbox*`), `apt` sources/hooks, `debconf`, RPM scriptlets, AUR helpers (`paru`/`yay`) all behave identically to the user's CLI. | **Partial / high effort.** Must re-implement every config option, hook runner UX, download sandboxing, GPG prompt, conffile diff UI, and AUR build orchestration (`paru` still shells out to `pacman`/`makepkg`!). | **Good** on Fedora for `dnf5` operations once daemon is configured; unavailable for Arch `pacman`/AUR or Debian `apt` (without PackageKit). |
| **License impact** | **None.** Spawning `pacman`/`apt`/`dnf5` over a PTY imposes no copyleft obligation on rig. | **Copyleft!** Both `alpm 5.0.2` (**GPL-3.0**) and `rust-apt 0.12.0` (**GPL-3.0-or-later**) on crates.io are GPL-3.0. | **MIT** (`zbus`). |
| **Structured progress** | **Backend-dependent.** Good on `apt` (`APT::Status-Fd`); absent on `pacman` CLI and `dnf5` CLI (PTY visual output + honest indeterminate phase). | **Complete.** Typed download/transaction/event/question callbacks on all three stacks. | **Complete** on `dnf5daemon-server` (typed download + transaction D-Bus signals). |
| **Maintenance burden** | **Low.** One PTY execution engine shared across all CLI backends, plus optional per-backend structured side-channels. | **High.** Per-distro FFI bindings, build toolchains (`clang`/bindgen/C++), SONAME rebuilds, cross-distro CI matrices. | **Medium.** Extra optional adapter crate per daemon (great Phase 2+ enhancement for Fedora). |

**Bottom line:** Core v2 should **wrap CLIs in a unified PTY engine** (matching `topgrade` and the execution side of `paru`/`pacseek`), supplemented by **zero-FFI structured side-channels** where distros provide them: `APT::Status-Fd` / `APT::Status-deb822-Fd` for APT, and (later) `dnf5daemon-server` over D-Bus (`zbus`) for Fedora. Avoid linking `libalpm`, `libapt-pkg`, or `libdnf5` directly into the core binary.

---

## 2. Mature Rust TUI Architectures

| Project / Doc | Workspace Layout | State & Event Model | Async / Background Work | Key Lesson for rig v2 | Primary Source |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Ratatui official patterns & templates** | Templates for simple/async/component apps | Documents three canonical patterns: **TEA / Elm** (`Model` -> `update(msg)` -> `view`), **Component** (trait with per-widget `init`/`handle_events`/`update`/`draw`), and **Flux** (`Action` -> `Dispatcher` -> `Store` -> `View`). | Async `EventStream` + channel feeding unified messages/actions into main loop. | TEA (`AppState`, pure-ish `update(state, Msg) -> Vec<Effect>`, pure `view(&AppState, &mut Frame)`) makes state transitions unit-testable without a terminal. | [patterns](https://ratatui.rs/concepts/application-patterns/), [TEA](https://ratatui.rs/concepts/application-patterns/the-elm-architecture/), [Component](https://ratatui.rs/concepts/application-patterns/component-architecture/), [Flux](https://ratatui.rs/concepts/application-patterns/flux-architecture/), [templates](https://github.com/ratatui/templates) |
| **`gitui`** | Workspace: `asyncgit`, `filetreelist`, `git2-hooks`, `git2-testing`, `scopetime` + root `gitui` crate. | Central `App` controller dispatching events to active tab/component and a popup stack; keybindings loaded from config. | Dedicated `asyncgit` crate running `git2`/`gix` + `rayon = "1.11"` jobs off the UI thread; communicates via **`crossbeam-channel = "0.5"`**. | Isolate backend/domain work in a dedicated crate (`asyncgit` analog -> `rig-backends` + `rig-exec`) so the UI crate never blocks or performs I/O directly. | [`Cargo.toml`](https://raw.githubusercontent.com/gitui-org/gitui/master/Cargo.toml), [`asyncgit/Cargo.toml`](https://raw.githubusercontent.com/gitui-org/gitui/master/asyncgit/Cargo.toml) |
| **`yazi` `26.9.1`** | Multi-crate workspace (`resolver = "3"`, `edition = "2024"`, `rust-version = "1.100.1"`, `members = ["yazi-*"]`). | Separates `yazi-fm` (app shell), `yazi-core` (state), `yazi-actor` (message handlers), `yazi-config`, `yazi-fs`, `yazi-dds`, `yazi-plugin`, `yazi-adapter`, `yazi-term`. | **`yazi-scheduler`** runs concurrent Tokio I/O jobs, previews, and background processes with progress tracking and cancellation. Release profile: `lto = true`, `codegen-units = 1`, `panic = "abort"`, `strip = true`. | Strict crate boundaries enforce invariants at compile time; cancellation + task tracking belong in a dedicated scheduler/runtime layer, not ad-hoc spawns inside widgets. | [`Cargo.toml`](https://raw.githubusercontent.com/sxyazi/yazi/main/Cargo.toml), [repo](https://github.com/sxyazi/yazi) |
| **`bottom` `0.15.0`** | Single crate with clear module split (`app`, `collection`, `event`, `canvas`). Uses `ratatui = "0.30.2"`, `ratatui-core = "0.1.2"`, `ratatui-crossterm = "0.1.2"`, `crossterm = "0.29.0"`. | Typed **`BottomEvent`** enum (`Resize`, `KeyInput`, `MouseInput`, `PasteEvent`, `Update(Box<Data>)`, `Clean`, `Terminate`) and **`CollectionThreadEvent`** (`Reset`). | Dedicated OS harvester thread communicates snapshots over `std::sync::mpsc::Sender` to main loop; UI never calls OS metrics APIs directly. | Boxing large payloads (`Update(Box<Data>)`) keeps the `Event`/`Msg` enum small; separating worker-inbound commands from UI-inbound events avoids bidirectional locking. | [`Cargo.toml`](https://raw.githubusercontent.com/ClementTsang/bottom/main/Cargo.toml), [`src/event.rs`](https://raw.githubusercontent.com/ClementTsang/bottom/main/src/event.rs) |
| **`atuin` `18.29.0`** | Large Cargo workspace (`crates/*`, `rust-version = "1.95.0"`): `atuin`, `atuin-client`, `atuin-common`, `atuin-daemon`, `atuin-history`, `atuin-kv`, `atuin-server`, `atuin-pty-proxy`, etc. | CLI binary (`crates/atuin`) drives Ratatui + Crossterm TUI over `atuin-client` domain/DB layer; background gRPC daemon handles hooks. | Decouples local DB/history/sync libraries from TUI rendering. | Splitting pure domain types (`rig-core`) from runtime adapters allows sharing models cleanly between CLI commands and TUI screens. | [`Cargo.toml`](https://raw.githubusercontent.com/atuinsh/atuin/main/Cargo.toml), [repo](https://github.com/atuinsh/atuin) |

**Architectural synthesis for rig v2:** Adopt Ratatui's **TEA (`AppState` + `update(state, Msg) -> Vec<Effect>` + `view(&AppState, &mut Frame)`)** across a lean workspace (`rig-core`, `rig-backends`, `rig-exec`, `rig-tui`, `rig` binary), mirroring `gitui`'s isolation of I/O, `bottom`'s typed single-channel `Msg` enum (boxing large snapshots), and `yazi`'s cancellable, generation-tagged background job execution.

---

## 3. Terminal Emulation & PTY Embedding in Rust

### 3.1 Terminal Emulation Crate Comparison

All crates.io metadata queried live on **2026-12-19** from `https://crates.io/api/v1/crates/<name>`.

| Crate | Latest Stable (Date) | MSRV | License | Normal Deps | Reflow on Resize | SGR / Color Support | Scrollback / Alt Screen | Maintenance & Key Caveats | `musl` Static |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **[`vt100`](https://crates.io/crates/vt100)** (`doy/vt100-rust`) | **`0.18.1`** (2026-10-19) | `1.85` (ed. 2024) | MIT | **4** (`itoa`, `unicode-width`, `vte`, opt `embedded-io`) | **NO.** [`src/grid.rs:141-143`](https://raw.githubusercontent.com/doy/vt100-rust/master/src/grid.rs) calls `row.resize(size.cols(), Cell::new())`, truncating/padding lines instead of reflowing. | `BOLD`, `DIM`, `ITALIC`, `UNDERLINE`, `INVERSE`; `Color::{Default, Idx(u8), Rgb(u8,u8,u8)}` ([`src/attrs.rs`](https://raw.githubusercontent.com/doy/vt100-rust/master/src/attrs.rs)). Missing strikethrough, blink, hidden, curly/colored underline. | Yes: `Scrollback::Enabled { capacity }` (`VecDeque`), alt screen, `Callbacks::on_scroll`, `contents_formatted_basic` (added in 0.18.0). | Actively maintained. **Breaking in 0.18.0**: `NonZeroU16` sizes, UTF-8 `String` return types instead of `Vec<u8>`. Uses `unicode-width 0.2`. | Pure Rust — **Easy** |
| **[`alacritty_terminal`](https://crates.io/crates/alacritty_terminal)** (`alacritty/alacritty`) | **`0.26.0`** (2026-04-06) | `1.85.0` | Apache-2.0 | **17** (`vte 0.15`, `rustix 1.0`, `rustix-openpty 0.2`, `polling 3.8`, `parking_lot`, `regex-automata`, `signal-hook`, `unicode-width 0.2`, `base64`, `libc`, opt `serde`, plus Windows deps) | **YES.** Dedicated [`src/grid/resize.rs`](https://raw.githubusercontent.com/alacritty/alacritty/master/alacritty_terminal/src/grid/resize.rs) with `grow_columns`/`shrink_columns` controlled by `reflow: bool`. | Full production VT/ANSI engine (truecolor, 256-color, full SGR flags, wide chars, synchronized updates, CSI cursor movement). | Yes: optimized ring-buffer grid, scrollback, alt screen, selection, vi mode. | Very active, battle-tested. Includes built-in PTY + `EventLoop` + `FairMutex`. Slightly heavier API & dep tree; no built-in Ratatui widget (write thin adapter). | Pure Rust on Linux — **Easy** |
| **[`avt`](https://crates.io/crates/avt)** (`asciinema/avt`) | **`0.21.0`** (2026-11-17) | `1.86.0` (ed. 2024) | Apache-2.0 | **1** (`unicode-width 0.2`) | **YES.** [`src/buffer.rs:291-336`](https://raw.githubusercontent.com/asciinema/avt/main/src/buffer.rs) implements `reflow()` preserving cursor & saved cursor. | `Bold`, `Faint`, `Italic`, `Underline`, `Strikethrough`, `Blink`, `Inverse`; `Color::{Indexed(u8), RGB(Rgb)}` ([`src/pen.rs`](https://raw.githubusercontent.com/asciinema/avt/main/src/pen.rs), [`src/color.rs`](https://raw.githubusercontent.com/asciinema/avt/main/src/color.rs)). | Yes: primary + alt screen, bounded/unlimited scrollback, composable **`DirtyRows`**, **`Transcript`**, and **OSC 133** observers. | Very active (powers asciinema CLI/player/server/agg). `no_std + alloc`! Pre-1.0 (API still settling). No built-in Ratatui widget (small ~30-line cell renderer needed). Does not handle keyboard/mouse input encoding (rig passes keys straight to PTY anyway). | `no_std + alloc` — **Trivial** |
| **`wezterm-term`** (`wezterm/wezterm`) | **Not on crates.io** (Git `0.1.0`) | Unpinned | MIT | Heavy workspace graph: `termwiz`, `wezterm-{bidi,cell,escape-parser,surface,dynamic}`, `image`, `lru`, `csscolorparser`, `finl_unicode`, `unicode-normalization`, `terminfo`, `miniz_oxide`, etc. ([`term/Cargo.toml`](https://raw.githubusercontent.com/wezterm/wezterm/main/term/Cargo.toml)) | Full WezTerm emulation (detailed reflow internals not re-read line-by-line in this pass). | Full truecolor, SGR, hyperlinks, graphics (`use_image` enabled unconditionally in `term/Cargo.toml`). | Full scrollback + alt screen. | Internal crate with **no crates.io release and no stability guarantee**; requires Git commit pinning and pulls image/bidi/regex deps. | Feasible, heavy build |
| **[`termwiz`](https://crates.io/crates/termwiz)** (`wezterm/wezterm`) | **`0.23.3`** (2025-03-20) | Unspecified | MIT | **38** (incl. `fancy-regex`, `pest`/`pest_derive`, `nix 0.29`, `filedescriptor`, `finl_unicode`, `ordered-float`, `fixedbitset`, etc.) | Support library (not a full terminal state machine; that's `wezterm-term`). | Rich escape parser + `Surface`/`Cell` diffing, truecolor, hyperlinks, images. | `Surface` grid, not full PTY emulator. | Last crates.io release March 2025; heavy dep tree for rig's needs. | Feasible, heavy |
| **[`tui-term`](https://crates.io/crates/tui-term)** (`a-kenji/tui-term`) | **`0.3.4`** (2026-04-07) | `1.86.0` (crates.io) / `1.88.0` (`master`) | MIT | **4** (`ratatui-core ^0.1.0`, `ratatui-widgets ^0.3.0`, opt **`vt100 ^0.16.2`**, opt `portable-pty ^0.9.0`) | **NO** (inherits `vt100`). | Inherits `vt100` limits (no strikethrough/blink/curly underline). | Inherits `vt100`. | **Version skew:** published `0.3.4` pins `vt100 ^0.16.2`, while `vt100` is at `0.18.1` (`master` bumped to `0.18.1` in unreleased state). README marks project "work in progress"; `unstable` feature wraps `portable-pty` oneshot only. Compatible with `ratatui 0.30`. | Pure Rust — **Easy** |
| **[`libghostty-vt`](https://crates.io/crates/libghostty-vt)** (`uzaaft/libghostty-rs`) | **`0.2.2`** (2026-09-28) | `1.90` (crates.io) / **`1.96`** (`master` README) | MIT OR Apache-2.0 | **7** (`libghostty-vt-sys 0.2.2`, `bitflags`, `int-enum`, opt `allocator-api2`/`tracing`/`log`/`png`) | Yes (Ghostty 1.1.0 core; reflow internals in Zig upstream, not line-audited here). | Full Ghostty VT core (CSI/ESC/DCS/OSC/APC, truecolor, graphemes). | Yes (tracked grid refs, scrollback, `RenderState`). | Wraps C ABI (`ghostty/vt.h`). Handles are **`!Send + !Sync`**. Requires system `libghostty-vt` via `pkg-config` **or** `vendored` feature building Ghostty `1.1.0` with **Zig toolchain** ([`build.rs`](https://raw.githubusercontent.com/uzaaft/libghostty-rs/master/crates/libghostty-vt-sys/build.rs)). Early pre-1.0 wrapper; steep build/packaging complexity. | **Hard** (requires Zig static build or distro lib) |
| **[`vte`](https://crates.io/crates/vte)** (`alacritty/vte`) | **`0.15.0`** (2025-02-02) | `1.62.1` | Apache-2.0 OR MIT | **6** (`arrayvec`, `memchr`, opt `bitflags`/`cursor-icon`/`log`/`serde`) | N/A (parser only, no grid) | Parser only (used under `vt100` and `alacritty_terminal`). | N/A | Very stable foundational parser if writing a custom screen buffer (unnecessary when `avt` or `alacritty_terminal` exists). | Pure Rust — **Trivial** |
| **[`shpool_vt100`](https://crates.io/crates/shpool_vt100)** | **`0.1.3`** (2025-02-25) | Unspecified | MIT | 4 (`itoa`, `log`, `unicode-width 0.1`, `vte 0.15`) | Fork of older `vt100` (`unicode-width 0.1`) | Same lineage as `vt100` | Scrollback fork | Stale relative to `vt100 0.18.1`. | Pure Rust |
| **[`term_grid`](https://crates.io/crates/term_grid)** | **`0.2.0`** (2020-04-26) | Unspecified | MIT | 1 | N/A | **Not a VT emulator** (multi-column text layout helper, abandoned 2020). | N/A | Do not confuse with terminal emulators. | N/A |

*Performance note:* Quantitative MB/s throughput benchmarks were **not run** in this research phase (per `no-fake-data`, no guessed numbers are reported). Measure `avt` vs `vt100` vs `alacritty_terminal` with `criterion` on recorded real `pacman`/`apt` PTY captures before finalizing if throughput is tight.

### 3.2 PTY Spawning Crate Comparison (Brief)

| Crate | Latest Stable (Date) | Normal Deps | Notes |
| :--- | :--- | :--- | :--- |
| **[`portable-pty`](https://crates.io/crates/portable-pty)** (`wezterm/wezterm`) | `0.9.0` (2025-02-11) | 15 (incl. `nix 0.28`, `filedescriptor`, `serial2`, `shared_library`, `shell-words`, `winapi 0.3`, `winreg`) | Cross-platform (Linux/macOS/Windows); heavier dep tree, hasn't released in ~22 months as of 2026-12. |
| **[`pty-process`](https://crates.io/crates/pty-process)** (`git.tozt.net/pty-process`) | `0.5.4` (2026-10-19) | **2** (`rustix ^1.1.5`, opt `tokio ^1.53.3`) | Minimal Unix-only PTY crate built on `rustix`; actively maintained. Ideal for Linux-only rig v2 if cross-platform Windows PTY is not required. |
| **`rustix-openpty`** (`0.2.x`) | Used by `alacritty_terminal` | Minimal | Low-level openpty primitive only (caller manages `setsid`, `TIOCSCTTY`, `TIOCSWINSZ`, `Command`). |

### 3.3 Embedding Live Subprocess PTY Output Without Stalling the Child

Synthesizing `alacritty_terminal`'s production event loop ([`src/event_loop.rs`](https://raw.githubusercontent.com/alacritty/alacritty/master/alacritty_terminal/src/event_loop.rs)) with `rust-tui-conventions`:

```mermaid
flowchart LR
    Child["Package Manager Child (setsid + TIOCSCTTY)"] -- "stdout/stderr" --> PtySlave["PTY Slave"]
    PtySlave --> PtyMaster["PTY Master (non-blocking)"]
    PtyMaster -- "read(buf[1 MiB])" --> Reader["Dedicated OS Reader Thread"]
    Reader -- "feed bytes + dirty/transcript" --> Vte["VT Screen State (avt / alacritty_terminal)"]
    Vte -- "bounded lock / latest snapshot (watch / Arc<Mutex>)" --> UI["UI Thread (<=60 fps dirty-driven)"]
    UI -- "TIOCSWINSZ on pane resize" --> PtyMaster
    UI -- "keyboard bytes (interactive prompts)" --> PtyMaster
    Child -. "optional side-channel fd (e.g. APT::Status-Fd)" .-> StatusReader["Side-Channel Line Reader"]
    StatusReader -- "Msg::Progress (throttled)" --> UI
    UI -- "killpg(-pgid, SIGTERM -> SIGKILL)" --> Child
```

Critical engineering details verified from `alacritty_terminal/src/event_loop.rs` and Unix PTY semantics:

1. **Decouple reader from UI (no backpressure into the child):** Never block the PTY reader waiting on a bounded UI message channel (`ch <- msg` style). If the UI stalls during a redraw, the PTY kernel buffer fills and blocks the child package manager mid-dpkg/pacman transaction. Instead, the dedicated OS reader thread continuously drains the master fd into the VT parser state, and publishes a **latest-state snapshot** (or shares the screen behind a fair lock / `watch` channel) plus a coalesced `Wakeup` signal.
2. **Bound lock hold time (prevent reader-starving-renderer):** `alacritty_terminal/src/event_loop.rs:24-27, 159-162` uses `READ_BUFFER_SIZE = 0x10_0000` (1 MiB) and **`MAX_LOCKED_READ = u16::MAX` (65,535 bytes)** with a `FairMutex` + `.lease()`, yielding back to the poll loop so a high-throughput child cannot starve the UI thread's render lock.
3. **Synchronized output (CSI `?2026h`/`?2026l`):** `alacritty_terminal` suppresses `Event::Wakeup` when all processed bytes were inside a synchronized-update block (`sync_bytes_count() < processed`), preventing half-drawn frames, with a timeout fallback (`stop_sync`) if a child crashes mid-block.
4. **Linux `EIO` and EOF draining (do NOT use a blind 200 ms exit timer):** On Linux, `read()` on the master side of a PTY returns **`EIO`** when the slave side closes ([`alacritty_terminal/src/event_loop.rs:278-286`](https://raw.githubusercontent.com/alacritty/alacritty/master/alacritty_terminal/src/event_loop.rs)), and `ChildEvent::Exited` can arrive via `SIGCHLD` while trailing bytes still sit in the PTY buffer. Alacritty ignores `EIO` to wait for exit and executes a final `drain_on_exit` read before tearing down; draining until `EIO`/`Ok(0)`/`WouldBlock` ensures trailing error lines are never dropped.
5. **Dynamic resize (`TIOCSWINSZ`):** Whenever the inner PTY widget `Rect` changes (including initial spawn — never hardcode `100x32`!), send `TIOCSWINSZ` on the master fd (which makes the kernel deliver `SIGWINCH` to the foreground process group) AND resize the VT grid to match.
6. **Process-group lifecycle & signals:** Spawn the child in its own session/process group (`setsid()` + `TIOCSCTTY` on the slave fd — handled automatically by `pty-process`/`portable-pty`). On cancel/abort, send `killpg(pgid, SIGTERM)`, wait a grace period (and warn if package manager is mid-unpack/commit — cancelling dpkg/pacman mid-transaction can leave locks/half-configured state!), escalating to `SIGKILL` only when forced.
7. *Note on other tools:* `mprocs` and `zellij` `Cargo.toml` files were probed, but their internal PTY reader loops were **not** audited line-by-line in this pass (missing paths returned 404).

---

## 4. Machine-Readable Progress Interfaces per Package Manager

### 4.1 `apt` / `dpkg` (Debian / Ubuntu)

#### `APT::Status-Fd=<N>` Protocol (Primary Sources: [`doc/progress-reporting.md`](https://salsa.debian.org/apt-team/apt/-/raw/main/doc/progress-reporting.md), [`apt-pkg/acquire.cc:1465-1515`](https://salsa.debian.org/apt-team/apt/-/raw/main/apt-pkg/acquire.cc), [`apt-pkg/install-progress.cc:82-146`](https://salsa.debian.org/apt-team/apt/-/raw/main/apt-pkg/install-progress.cc))

Colon-delimited lines written to file descriptor `N` (must satisfy **`N > 0`**, typically `3` or higher — `fd == 0` is ignored in `acquire.cc:1489` and `install-progress.cc:41`):

| Prefix | Exact Format | Field Notes & Ranges |
| :--- | :--- | :--- |
| **`pmstatus`** | `pmstatus:<pkg>:<TotalPercentage>:<msg>` | `pkg` has `:arch` stripped (`StringSplit(PackageName, ":")[0]`); `TotalPercentage` is `Done / float(Total) * 100` (`0.0000`–`100.0000`, `std::fixed`, `precision(4)`, **`std::locale::classic()`** so decimal point is always `.`); `msg` is **gettext-localized** human description. Special package `"dpkg-exec"` sent when forking dpkg. |
| **`dlstatus`** | `dlstatus:<AlreadyDownloaded>:<TotalPercentage>:<msg>` | Computed in `acquire.cc:1468`: **`0.8 * (CurrentBytes/TotalBytes * 100.0) + 0.2 * (CurrentItems/TotalItems * 100.0)`** (80% bytes, 20% item count — not pure byte fraction!). `AlreadyDownloaded` is 1-based item index `i`; `precision(4)` with `std::locale::classic()`; `msg` is **localized** (`Retrieving file %li of %li (%s remaining)`). |
| **`pmerror`** | `pmerror:<pkg-or-deb>:<TotalPercentage>:<error>` | Sent on dpkg failure (`install-progress.cc:117`). |
| **`pmconffile`** | `pmconffile:<conffile>:<percent>:'<old>' '<new>' <useredited> <distedited>` | Conffile modification prompt (`doc/progress-reporting.md`, `install-progress.cc:126`). |
| **`media-change`** | `media-change:<medium>:<drive>:<msg>` | Optical media swap prompt (`doc/progress-reporting.md`). |

**Bonus — newer Deb822 variant:** [`apt-pkg/install-progress.cc:35-42, 152-222`](https://salsa.debian.org/apt-team/apt/-/raw/main/apt-pkg/install-progress.cc) also implements **`APT::Status-deb822-Fd=<N>`**, emitting blank-line-separated stanzas (`Status: progress|Error|ConfFile`, optional `Package: <pkg>`, `Percent: <0.0000..100.0000>`, `Message: <msg>`) with `std::locale::classic()` — cleaner against colons inside messages/paths/versions. (Note: `dlstatus` only checks `APT::Status-Fd` in `acquire.cc:1489`, so keep `APT::Status-Fd` for download progress!)

**Localization & non-interactive setup:**
- Pass `LC_ALL=C` if English `msg` strings are desired (though numeric fields are already locale-independent via `std::locale::classic()`).
- Pass `DEBIAN_FRONTEND=noninteractive` to suppress debconf interactive prompts when running unattended (note: `debconf(7)` documents `noninteractive`, verified via Debian manpages snippet; full `debconf(7)` HTML text was not read end-to-end). Conffile conflicts still need either PTY interaction or explicit dpkg options (`--force-confdef --force-confold`) only when user opts in.
- **`APT::Status-Fd` sets `FD_CLOEXEC` before forking `dpkg`** (`install-progress.cc:101-102`), so `dpkg` cannot accidentally clobber APT's status pipe.

#### `dpkg --status-fd <N>` (Primary Source: [`dpkg(1)` Debian manpage](https://manpages.debian.org/testing/dpkg/dpkg.1.en.html), confirmed via `search_web` excerpt)
- `status: <package>: <status>` (`not-installed`, `unpacked`, `half-configured`, `installed`, `half-installed`, `triggers-awaited`, `triggers-pending`)
- `status: <package> : error : <extended-error-message>` (embedded newlines replaced with spaces)
- `status: <file> : conffile-prompt : '<real-old>' '<real-new>' <useredited> <distedited>`
- `processing: <phase>: <package>` where `<phase>` is `upgrade`, `install`, `configure`, `trigproc`, `disappear`, `remove`, or `purge` (emitted *before* the phase starts).

**Important:** Using `APT::Status-Fd` **replaces** the v1 mistake of regex-counting `Unpacking x` + `Setting up x` (which double-counted packages).

---

### 4.2 `pacman` / `libalpm` (Arch / CachyOS)

**Verified directly against local `pacman 7.1.0.r9.g54d9411-6` / `libalpm 16.0.1` and upstream `gitlab.archlinux.org/pacman/pacman`.**

#### CLI Behavior (NO Machine-Readable Progress Mode)
- **Confirmed:** `pacman` has **no** `--status-fd`, `--json`, or machine-readable progress flag (`man pacman`).
- `--print` / `--print-format <format>` implies dry-run target listing only (supports `%n`, `%v`, `%r`, `%s`, `%l`, etc.) — **useful for pre-flight transaction summaries and sizes**, not live progress.
- `--noconfirm` / `--confirm`: non-interactive default answers.
- `--noprogressbar` / `NoProgressBar`: disables progress bars completely.
- `ParallelDownloads = N` (`pacman.conf(5)`): concurrent download streams; multibar UI redraws active bars using CSI cursor-up/down (`console_cursor_goto_bar` in [`callback.c:718-726`](https://gitlab.archlinux.org/pacman/pacman/-/raw/master/src/pacman/callback.c)).
- `DownloadUser = username`, `DisableSandbox` (`DisableSandboxFilesystem`, `DisableSandboxSyscalls`, `DisableSandboxNetwork`) (`pacman.conf(5)`): Landlock/seccomp/netns sandboxing in pacman 7.x; hooks can request `NetworkAccess = allowed` (`alpm-hooks(5)`).
- `ILoveCandy` (`config->chomp`): draws `\033[1;33mC\033[m`/`c` animation (`callback.c:164-172`).
- **`PrettyProgressBar`** (present in host CachyOS `pacman.conf(5)`): uses **Private Use Area Unicode `U+EE00..U+EE05`** glyphs to draw bars — renders as tofu boxes if the outer terminal font lacks those glyphs!
- **Refresh throttle:** pacman itself defines `#define UPDATE_SPEED_MS 200` (`callback.c:53`).
- **`COLUMNS` & `isatty` trap:** [`util.c:227-254`](https://gitlab.archlinux.org/pacman/pacman/-/raw/master/src/pacman/util.c) checks `getenv("COLUMNS")` **first**; only if unset does it query `TIOCGWINSZ` on `STDOUT_FILENO` when `isatty(STDOUT_FILENO)` is true (otherwise `getcols_fd` returns `0`). In [`callback.c:712-715`](https://gitlab.archlinux.org/pacman/pacman/-/raw/master/src/pacman/callback.c), `dload_progressbar_enabled()` returns `!config->noprogressbar && (getcols() != 0)`. Thus piping pacman without `COLUMNS` silently disables download bars; setting `COLUMNS` without a PTY tricks pacman into emitting ANSI cursor-movement bars onto a pipe.
- **`NO_COLOR` is NOT supported:** Searching upstream `src/pacman/conf.c`, `src/pacman/pacman.c`, and `src/pacman/util.c` found **zero occurrences of `NO_COLOR`**. `Color` in `pacman.conf` checks `isatty(fileno(stdout))` (`conf.c:623-625`). Pass `--color never` explicitly when honoring `NO_COLOR`!
- **Localization:** `pacman.c:266` calls `setlocale(LC_ALL, "")`.

#### `libalpm` Callbacks (Local `/usr/include/alpm.h`, `libalpm 16.0.1`)
- **`alpm_cb_download`** (`alpm.h:1212-1213`): `(void *ctx, const char *filename, alpm_download_event_type_t event, void *data)` where events are `ALPM_DOWNLOAD_INIT` (`optional`), `ALPM_DOWNLOAD_PROGRESS` (`off_t downloaded`, `off_t total`), `ALPM_DOWNLOAD_RETRY` (`int resume`), `ALPM_DOWNLOAD_COMPLETED` (`off_t total`, `int result`: `0` ok, `1` up-to-date, `-1` error).
- **`alpm_cb_progress`** (`alpm.h:1153-1154`): `(void *ctx, alpm_progress_t progress, const char *pkg, int percent, size_t howmany, size_t current)`. `alpm_progress_t` covers `ADD_START`, `UPGRADE_START`, `DOWNGRADE_START`, `REINSTALL_START`, `REMOVE_START`, `CONFLICTS_START`, `DISKSPACE_START`, `INTEGRITY_START`, `LOAD_START`, `KEYRING_START`.
- **`alpm_cb_event`** (`alpm.h:967`): typed lifecycle events (`CHECKDEPS_*`, `FILECONFLICTS_*`, `RESOLVEDEPS_*`, `INTERCONFLICTS_*`, `TRANSACTION_*`, `PACKAGE_OPERATION_START/DONE`, `SCRIPTLET_INFO`, `DB_RETRIEVE_*`, `PKG_RETRIEVE_*`, `DISKSPACE_*`, `OPTDEP_REMOVAL`, `DATABASE_MISSING`, `KEYRING_*`, `KEY_DOWNLOAD_*`, `PACNEW_CREATED`, `PACSAVE_CREATED`, `HOOK_START/DONE`, `HOOK_RUN_START/DONE`).
- **`alpm_cb_question`** (`alpm.h:1114`): bitmask enum (`INSTALL_IGNOREPKG`, `REPLACE_PKG`, `CONFLICT_PKG`, `CORRUPTED_PKG`, `REMOVE_PKGS`, `SELECT_PROVIDER`, `IMPORT_KEY`).

---

### 4.3 `dnf4` vs. `dnf5` / `libdnf5` (Fedora / RHEL)

- **CLI:** No machine-readable progress flag exists on `dnf5 install` or `dnf5 upgrade` (checked [`install.8.rst`](https://raw.githubusercontent.com/rpm-software-management/dnf5/main/doc/commands/install.8.rst), [`upgrade.8.rst`](https://raw.githubusercontent.com/rpm-software-management/dnf5/main/doc/commands/upgrade.8.rst), [`repoquery.8.rst`](https://raw.githubusercontent.com/rpm-software-management/dnf5/main/doc/commands/repoquery.8.rst) — zero hits for `json`). **`--json` is documented for `dnf5 history list` and `dnf5 history info` only** ([`history.8.rst`](https://raw.githubusercontent.com/rpm-software-management/dnf5/main/doc/commands/history.8.rst)). *(DNF4 is legacy Python/libdnf; superseded by DNF5 as Fedora default.)*
- **`libdnf5` C++ Callbacks:**
  - `libdnf5::repo::DownloadCallbacks` ([`download_callbacks.hpp`](https://raw.githubusercontent.com/rpm-software-management/dnf5/main/include/libdnf5/repo/download_callbacks.hpp)): `add_new_download(user_data, description, total_to_download)`, `progress(user_cb_data, total_to_download, downloaded)`, `end(user_cb_data, TransferStatus { SUCCESSFUL, ALREADYEXISTS, ERROR }, msg)`, `mirror_failure(...)`, `fastest_mirror(user_cb_data, FastestMirrorStage, ptr)`.
  - `libdnf5::rpm::TransactionCallbacks` ([`transaction_callbacks.hpp`](https://raw.githubusercontent.com/rpm-software-management/dnf5/main/include/libdnf5/rpm/transaction_callbacks.hpp)): `before_begin(total)`, `after_complete(success)`, `install_{start,progress,stop}`, `uninstall_{start,progress,stop}`, `transaction_{start,progress,stop}`, `verify_{start,progress,stop}`, `elem_progress`, `script_{start,stop,error}`, `unpack_error`, `cpio_error`.
- **`dnf5daemon-server` D-Bus API (Huge Rust Opportunity!):** [`dnf5daemon-server/dbus.hpp`](https://raw.githubusercontent.com/rpm-software-management/dnf5/main/dnf5daemon-server/dbus.hpp) defines typed interfaces (`org.rpm.dnf.v0.Base`, `rpm.Repo`, `rpm.Rpm`, `Goal`, `comps.Group`, `History`, `Advisory`, `Offline`, `SessionManager`) and **full structured progress signals**:
  - `download_add_new`, `download_progress`, `download_end`, `download_mirror_failure`
  - `repo_key_import_request`, `repo_key_imported`
  - `transaction_before_begin`, `transaction_after_complete`, `transaction_{transaction,verify,action}_{start,progress,stop}`, `transaction_script_{start,stop,error}`, `transaction_unpack_error`, `transaction_elem_progress`, `transaction_finished`.
  - Accessible in pure Rust via `zbus` with zero C++ FFI and clean Polkit privilege separation.

### 4.4 `rpm` Callbacks (Brief)

`rpmtsSetNotifyCallback(rpmts ts, rpmCallbackFunction notify, rpmCallbackData data)` receives `(h, what, amount, total, key, data)` with `RPMCALLBACK_*` events: `INST_{OPEN_FILE,CLOSE_FILE,START,PROGRESS}`, `TRANS_{START,PROGRESS,STOP}`, `UNINST_{START,PROGRESS,STOP}`, `UNPACK_ERROR`, `CPIO_ERROR`, `SCRIPT_ERROR` (per rpm.org API docs returned via `search_web`; raw `rpmts.h` was not directly fetched in this pass).

### 4.5 Future Awareness: `zypper` and `apk`

- **`zypper` (openSUSE):** `--non-interactive` (bypasses interactive prompts with defaults; reboot patches need `--non-interactive-include-reboot-patches`) and `-x` / `--xmlout` (structured XML output; confirmed in [`doc/zypper.8.txt`](https://raw.githubusercontent.com/openSUSE/zypper/master/doc/zypper.8.txt) for `<download-result>` etc.; exact `<progress>` XML attributes came from `search_web` and were **not** verified against `XmlOut.cc`, which returned 404).
- **`apk` (Alpine `apk-tools`):** `--progress[=AUTO]` and **`--progress-fd <FD>`** confirmed in [`doc/apk.8.scd:236-241`](https://gitlab.alpinelinux.org/alpine/apk-tools/-/raw/master/doc/apk.8.scd). The exact wire format written to `--progress-fd` could **not** be verified (`src/print.c` returned 404) — record a real capture when adding the `apk` backend.

### 4.6 Privilege Escalation (`sudo` / `doas`) and Lock Detection

#### Sudo / Askpass / Doas Best Practices & Pitfalls
- **`sudo -A` / `SUDO_ASKPASS`** (local `man sudo`): runs the executable pointed to by `SUDO_ASKPASS`, displays prompt, and reads the password from the helper's stdout. Never pass passwords on command lines or env vars.
  - Create helper inside a private **`0700` temp directory** with mode **`0700`**, delete immediately on exit/drop, and reject symlinks (`O_NOFOLLOW` / `tempfile::Builder`).
  - Probe cached credentials first with `sudo -n true` (non-interactive, fails cleanly if password needed). `sudo -v` refreshes the credential cache (default 5 min in sudoers).
  - Avoid `sudo -S` when the child shares stdin/PTY with interactive package-manager prompts (`dpkg`/conffile/`pacman` questions).
- **`sudoers(5)` `env_reset` & `closefrom` traps** (local `man sudoers`):
  - `env_reset` (default **on**) strips `LC_ALL`, `COLUMNS`, `DEBIAN_FRONTEND`, etc. unless listed in `env_keep`! To pass `DEBIAN_FRONTEND=noninteractive` or `LC_ALL=C` to the target command, place them via `sudo env DEBIAN_FRONTEND=noninteractive LC_ALL=C apt-get ...` (evaluated *after* sudo resets env).
  - **`closefrom` defaults to `3`** (`sudoers(5):2020-2024`): **sudo closes every fd >= 3 before exec'ing the child!** Therefore `sudo apt-get -o APT::Status-Fd=3` fails silently unless `closefrom_override` + `sudo -C 4` is configured in sudoers (rare default!). Reliable alternatives: run an explicit small root-owned/sudo-invoked wrapper script that redirects fd 3 to a private FIFO created safely (or `pkexec` / daemon IPC / `dnf5daemon`).
- **`doas(1)`** ([`man.openbsd.org/doas.1`](https://man.openbsd.org/doas.1)): has **NO `-A`, NO `SUDO_ASKPASS`, and NO `-S`**! It supports `-n` (non-interactive `nopass` check) only. If `doas` is the configured escalator and `-n` fails, fall back to interactive password entry inside the PTY rather than attempting askpass.

#### Package-Manager Lock Files (Verified from Primary Source)

| Ecosystem | Lock Path(s) | Mechanism & Handling Rule | Source |
| :--- | :--- | :--- | :--- |
| **`pacman` / `libalpm`** | `/var/lib/pacman/db.lck` (`<DBPath>/db.lck`) | Existence lockfile created by `libalpm`. Can be **stale** after a crash/SIGKILL. **Never auto-delete**; report path and advise user to check running processes first. | [`lib/libalpm/alpm.c:41`](https://gitlab.archlinux.org/pacman/pacman/-/raw/master/lib/libalpm/alpm.c) |
| **`apt` / `dpkg`** | `/var/lib/dpkg/lock-frontend`, `/var/lib/dpkg/lock`, `/var/cache/apt/archives/lock`, `/var/lib/apt/lists/lock` | Kernel POSIX byte-range locks (`fcntl`). Files normally **exist even when unlocked**! Never test by existence alone — use `F_GETLK` (read-only) or interpret lock-failure exit/message. | [`apt-pkg/deb/debsystem.cc:132-177`](https://salsa.debian.org/apt-team/apt/-/raw/main/apt-pkg/deb/debsystem.cc), [`apt-pkg/acquire.cc:180`](https://salsa.debian.org/apt-team/apt/-/raw/main/apt-pkg/acquire.cc) |
| **`dnf5` / `libdnf5` / `rpm`** | `/run/dnf/rpmtransaction.lock` (DNF5) and `%{_dbpath}/.rpm.lock` (RPM; typically `/usr/lib/sysimage/rpm/.rpm.lock` or `/var/lib/rpm/.rpm.lock`) | `fcntl` lock (`libdnf5::utils::Locker`); DNF5 writes active transaction metadata TOML into the lock file. Check read-only; never delete. | [`include/libdnf5/conf/const.hpp:48`](https://raw.githubusercontent.com/rpm-software-management/dnf5/main/include/libdnf5/conf/const.hpp), [`rpm/macros.in:729`](https://raw.githubusercontent.com/rpm-software-management/rpm/master/macros.in) |

---

## 5. Recommendations & Contradictions / Refinements to the Brief

1. **VT crate choice — `tui-term` + `vt100` caveats vs. `avt` / `alacritty_terminal`:**
   - Published **`tui-term 0.3.4`** pins **`vt100 ^0.16.2`**, whereas `vt100` is now at **`0.18.1`** (breaking `NonZeroU16` and `String` APIs; `tui-term` `master` bumped to `0.18.1` but is unreleased).
   - **`vt100 0.18.1` does NOT reflow lines on horizontal resize** (`src/grid.rs:141-143`) and omits SGR strikethrough, blink, hidden, and curly/colored underline (`src/attrs.rs`).
   - **Recommendation:** Evaluate **`avt 0.21.0`** (1 dep, `no_std`, reflows on resize, full basic SGR + truecolor, `DirtyRows` + `Transcript` observers, Apache-2.0) with a small (~30-line) Ratatui cell renderer as the leanest musl-friendly option — or **`alacritty_terminal 0.26.0`** if you also want battle-tested selection/vi-mode/synchronized-update handling and accept 17 deps. Only pick `tui-term 0.3.4` if zero custom renderer code outweighs missing reflow and being pinned to `vt100 0.16.x`.
   - Defer **`libghostty-vt`** for v2 (requires Zig toolchain for vendored static builds, `!Send`/`!Sync` handles, MSRV `1.96` on `master`).
2. **PTY crate choice:** Consider **`pty-process 0.5.4`** (2 deps, `rustix`, actively updated 2026-10) instead of `portable-pty 0.9.0` (15 deps, last release 2025-02) if Windows support is out of scope.
3. **`pacman` ignores `NO_COLOR`:** Upstream `pacman` source contains zero `NO_COLOR` checks. rig **must** pass `--color never` explicitly when `NO_COLOR` is set or when running the monochrome theme.
4. **`pacman` `PrettyProgressBar` & `ILoveCandy` glyphs:** Host CachyOS `pacman 7.1.0` supports `PrettyProgressBar` (`U+EE00..U+EE05` PUA glyphs) in `pacman.conf`. Warn or avoid assuming ASCII-only bars inside the embedded PTY; do **not** regex-parse `pacman`'s drawn bars.
5. **`pacman` `COLUMNS` & `!isatty`:** Never hardcode `COLUMNS` on a PTY child — let `TIOCGWINSZ` drive width dynamically across resizes. Piping `pacman` without a PTY silently disables download progress bars.
6. **Honest `no-fake-data` contract for `pacman` and `dnf5` CLI:** Neither `pacman` CLI nor `dnf5` CLI exposes a machine-readable progress stream. Under CLI wrapping, show the **real live embedded VT pane** plus an **indeterminate phase indicator** — never invent percentages or fall back to regex-scraping redraw frames. Use structured progress bars **only** where a real machine-readable stream exists (`APT::Status-Fd`, or optional future `dnf5daemon-server` D-Bus / privileged `libalpm` helper).
7. **`sudoers` `closefrom = 3` breaks direct `sudo apt-get -o APT::Status-Fd=3`:** Account for `sudo` closing fds `>= 3` by default. Do not assume `CommandExt::pre_exec` clearing `O_CLOEXEC` survives `sudo`.
8. **`sudoers` `env_reset` strips `LC_ALL` / `DEBIAN_FRONTEND` / `COLUMNS`:** Pass required child overrides via `sudo env VAR=val <cmd>` rather than only setting them on the `Command` spawning `sudo`.
9. **`doas` has no askpass (`-A`) or `-S`:** Do not make `SUDO_ASKPASS` mandatory across escalators; support direct PTY password prompting for `doas`.
10. **`dnf5daemon-server` D-Bus changes the Fedora calculus:** Although `dnf5` CLI lacks `--json` progress, `dnf5daemon-server` already exposes complete typed download + transaction D-Bus signals with Polkit auth. A future pure-Rust `zbus` backend avoids C++ `libdnf5` ABI coupling and preserves static `musl` builds.
11. **Native PM crates (`alpm`, `rust-apt`) are GPL-3.0 and ABI-fragile:** Keeping them out of core v2 avoids copyleft constraints, `libalpm` SONAME breakage, and `musl` static-link blockers.
12. **Do not use a fixed 200 ms post-exit PTY close timer:** Follow `alacritty_terminal`'s `EIO`-aware poll + `drain_on_exit` pattern so trailing error output is never truncated.
13. **Apt lock check must NOT rely on file existence:** `/var/lib/dpkg/lock*` files stay on disk when unlocked (POSIX `fcntl` locks). Only `pacman`'s `db.lck` uses existence semantics (and may still be stale).
