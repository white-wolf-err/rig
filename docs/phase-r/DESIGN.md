# Phase R4 Design Specification: `rig` v2 (`rig-rs`)

**Status:** Draft for user approval before Phase M0  
**Date:** `2026-12-19`  
**Inputs:** [AUDIT.md](file:///home/atomic/Projects/rig-rs/docs/phase-r/AUDIT.md) (R1, 23 findings), [PROBLEM-ANALYSIS.md](file:///home/atomic/Projects/rig-rs/docs/phase-r/PROBLEM-ANALYSIS.md) (R2, 8 root causes `RC-1`–`RC-8`, 32 regression tests `RT-01`–`RT-32`), [RESEARCH.md](file:///home/atomic/Projects/rig-rs/docs/phase-r/RESEARCH.md) (R3 consolidated synthesis), and companion docs [research-arch-pty.md](file:///home/atomic/Projects/rig-rs/docs/phase-r/research-arch-pty.md), [research-perf-ux.md](file:///home/atomic/Projects/rig-rs/docs/phase-r/research-perf-ux.md), [research-crates.md](file:///home/atomic/Projects/rig-rs/docs/phase-r/research-crates.md).

**Design goals (non-negotiable invariants):**
1. **Zero fake data, zero fake progress** ([no-fake-data](file:///home/atomic/Projects/rig-rs/.agents/skills/no-fake-data/SKILL.md)).
2. **UI never touches the filesystem, spawns processes, or imports a concrete backend** (enforced by Cargo crate boundaries).
3. **One unified PTY + VT engine**, zero prose-line regex progress parsing, zero backpressure into child processes.
4. **Zero plaintext credentials in child environments, argv, or AUR helper/PKGBUILD trees** (`F-01`).
5. **Sub-100 ms first frame (<50 ms target), <16 ms keystroke-to-filter at 100k+ packages, ~0% idle CPU, <100 MiB warm-cache RSS** (targets — to be measured, not claimed until benchmarked).
6. **WCAG 2.1 AA contrast across all shipped palettes**, SC 1.4.1 icon+label+color pairing, clean static `musl` binary.

---

## 1. Final Architecture

### 1.1 Workspace Crate Layout & Dependency DAG

Five lean crates eliminate `F-23` cross-layer imports (`backend/arch` leaked into 6 UI files in v1) and `F-17` shared mutable state at **compile time**:

```mermaid
flowchart TD
    Core["rig-core<br/>(pure domain types, zero I/O, zero async)<br/>PkgKey, PkgId, Package, AppliedChange, TxOp,<br/>ByteSize, parse_bytes, ProgressState, QueryAst,<br/>Config, LockStatus, ValidationStatus, UserError"]
    Exec["rig-exec<br/>(unified PTY + VT engine + auth + locks)<br/>pty-process 0.5.4, avt 0.21.0, FairMutex,<br/>EIO drain, Elevator (sudo/doas/socket askpass),<br/>APT Status-Fd FIFO wrapper, fcntl/db.lck checker"]
    Backends["rig-backends<br/>(Backend trait, Registry, QueryContext, Cache, History)<br/>arch (pacman/expac/checkupdates), aur (isolated),<br/>apt (M3), dnf5 (M3; optional zbus daemon M5+),<br/>rkyv/memmap2 atomic cache, JSONL audit & active_run"]
    Tui["rig-tui<br/>(pure TEA UI — NO std::fs, NO process, NO tokio::fs)<br/>AppState, Msg, Effect, update(), view(),<br/>single KeyBinding registry, Theme (6+1 palettes),<br/>SearchEngine (nucleo wrapped), TermSnapshot widget"]
    Bin["rig (binary crate — composition root)<br/>clap CLI, tokio runtime, Effect executor,<br/>crossterm EventStream + 60fps loop + DEC ?2026,<br/>tracing file logger, panic hook, signal handling"]

    Exec --> Core
    Backends --> Core
    Backends --> Exec
    Tui --> Core
    Bin --> Core
    Bin --> Exec
    Bin --> Backends
    Bin --> Tui
```

- **Strict enforcement:** `rig-tui` depends **only** on `rig-core` (plus pure rendering crates `ratatui-core`, `ratatui-widgets`, `tui-input`, `throbber-widgets-tui`, `nucleo`, optional `tachyonfx`, `unicode-width`). It is structurally impossible for a widget or view to call `std::fs`, spawn `pacman`, or import `rig-backends::arch`.
- **No `avt` leak into `rig-tui`:** `rig-exec` owns `avt::Vt` behind an internal `TerminalEmulator` trait and publishes an immutable `Arc<TermSnapshot>` (visible viewport cells at current `(cols, rows, scroll_offset)` + cursor + scrollback bounds + `dirty_gen: u64`). `rig-tui`'s custom `TermPaneWidget` simply blits `&TermSnapshot` into `ratatui::buffer::Buffer`. Viewport size is small (`120×34` ≈ 4,080 cells ≈ 64 KiB, only rebuilt when dirty and ≤60 fps), keeping `view()` lock-free and trivial to snapshot-test with `TestBackend`.
- **Optional future crate (M5+):** `rig-dnf5-dbus` (depends on `rig-core`, `zbus 6.7.0`) for `dnf5daemon-server` without polluting core dependency trees when disabled via feature flag.
- **v2.0 scope discipline (`RC-8`, `F-20`):** Keep `zypper`, `apk`, `flatpak`, `snap`, extra layout modes, and animated network telemetry HUD **out** of v2.0 core until `arch`/`aur`, `apt`, and `dnf5` pass real fixtures and container checks.

### 1.2 Shared Domain Types (`rig-core`)

Fixes `F-03` (stringly-typed `AppliedPackages`), `F-21` (4 byte-unit parsers, hardcoded `Validated: true`), and `F-23` (3× `reconcileInstalledStatus`):

- `PkgKey { backend: BackendId, repo: CompactString, scope: PkgScope, name: CompactString }` (kept from v1 `Worth keeping` — prevents collapsing overlapping repos or Flatpak scopes).
- `PkgId(u32)` — dense index into the single-owner `Catalog` slice (fixes `F-11` 5× heap duplication).
- `TxOp` enum: `Install | Upgrade | Downgrade | Reinstall | Remove | Purge` (exhaustive; zero string prefix parsing!).
- `AppliedChange { op: TxOp, key: PkgKey, old_ver: Option<CompactString>, new_ver: Option<CompactString> }` — emitted by `rig-exec`/`rig-backends` and consumed directly by `rig-tui::update` and `rig-backends::history` (`RT-26`).
- `ValidationStatus` enum: `Verified { checker: CompactString } | Unverified { reason: CompactString }` — replaces hardcoded `Validated: true` (`RT-31`).
- `ByteSize(u64)` + **one** `parse_bytes(&str) -> Result<ByteSize, ParseBytesError>` (explicit IEC `KiB`/`MiB`/`GiB`/`TiB` = `1024^n` vs SI `KB`/`MB`/`GB`/`TB` = `1000^n`, `proptest`-verified `RT-28`) + preformatted `format_bytes_iec` / `format_bytes_compact`.
- `reconcile_installed(&mut Catalog, &[InstalledEntry])` — single implementation reused across CLI, TUI, and backends.
- `UserError { what_failed: String, cause: Option<String>, tail_lines: Vec<String>, next_step: String }` — never surfaces a bare exit code.

### 1.3 TEA State Machine & Event Loop (`rig-tui` + `rig`)

Follows Ratatui TEA + `bottom`'s boxed large payloads + `yazi`'s generation-tagged scheduler (`RC-2`, `F-05`, `F-07`, `F-11`, `F-17`, `F-18`):

```rust
pub struct AppState {
    pub active_tab: Tab,                 // Install | Remove | Updates | Repos
    pub modal: Option<ModalState>,       // Confirm | Progress | Summary | Help | Password | DetailOverlay
    pub catalog: Arc<Catalog>,           // single-owner read-only snapshot; replaced atomically on SyncDone
    pub repo_counts: Vec<RepoSummary>,   // precomputed once per sync (fixes F-18 View() scan)
    pub selection: TableSelection,       // selected PkgId + scroll offset
    pub marked: BTreeSet<PkgKey>,        // multi-select queue (never invalidated by filter changes)
    pub search_input: Input,             // tui-input single-line state
    pub parsed_query: QueryAst,          // live forgiving parse
    pub search_view: SearchViewState,    // matched count + visible slice cache + match char indices
    pub progress: Option<ProgressState>, // strict no-fake-data state (see §1.6)
    pub term_snapshot: Option<Arc<TermSnapshot>>,
    pub term_expanded: bool,
    pub term_scroll: usize,
    pub sync_status: SyncStatus,         // Idle | Running { req_gen, started_at } | Failed(UserError)
    pub gens: GenerationTracker,         // sync_gen, search_gen, detail_gen, tx_gen
    pub theme: ResolvedTheme,
    pub icons: IconSet,
    pub reduced_motion: bool,
    pub dirty: bool,
    pub should_quit: bool,
}

pub enum Msg {
    Key(KeyEvent),                       // filtered to KeyEventKind::Press only
    Mouse(MouseEvent),
    Resize(u16, u16),
    Tick(Instant),                       // ONLY scheduled when spinner/anim/tx is active!
    CatalogLoaded { req_gen: u64, catalog: Box<Arc<Catalog>>, repos: Vec<RepoSummary>, source: CacheSource },
    SyncFinished { req_gen: u64, result: Result<Box<SyncSnapshot>, UserError> },
    SearchUpdated { req_gen: u64, total: u32, rows: Vec<SearchRow>, running: bool },
    DetailLoaded { req_gen: u64, key: PkgKey, detail: Box<Result<PkgDetail, UserError>> },
    PlanReady { req_gen: u64, plan: Box<Result<TxPlan, UserError>> },
    ProgressEvent { tx_gen: u64, event: ProgressDelta },
    TermSnapshotReady { tx_gen: u64, snap: Arc<TermSnapshot> },
    TxFinished { tx_gen: u64, outcome: Box<TxOutcome> },
    LockChecked { status: LockStatus },
    ConfigSaved(Result<(), UserError>),
    Error(UserError),
}

pub fn update(state: &mut AppState, msg: Msg) -> Vec<Effect>;
pub fn view(state: &AppState, frame: &mut Frame);
```

- **Pure runtime loop (`rig/src/runtime.rs`):**
  1. `tokio::select!` over: `crossterm::event::EventStream`, internal bounded `msg_rx`, `term_watch.changed()` (coalesced latest snapshot), and an **optional** `frame_timer` enabled **only** when `dirty || active_spinner || tx_running`. When idle: **no active timers** → ~0% CPU (`RT-14`).
  2. On wake, drain **all** immediately ready events (`try_recv()`) into `update()` before drawing.
  3. Cap redraws at **60 fps (`16.67 ms`)** with a trailing flush so the final frame is never dropped (`RT-13`).
  4. Wrap every `terminal.draw(|f| rig_tui::view(&state, f))` in `queue!(out, BeginSynchronizedUpdate)` … `execute!(out, EndSynchronizedUpdate)` (`DEC ?2026`, optionally gated by startup `DECRQM` probe).
  5. Layout heights (`body_height`) are computed strictly with `ratatui_core::layout::Layout` integer math, never by rendering widgets (`F-18`, `RT-16`).

### 1.4 Generation-Tagged Cancellable Async Tasks

Every spawned background effect (`Effect::RunSync`, `Effect::RunDetail`, `Effect::PlanTx`, `Effect::Search`) receives a monotonic `req_gen: u64` from `GenerationTracker` and a `tokio_util::sync::CancellationToken` (or `JoinHandle::abort()`):
- Starting a newer request for the same lane cancels the prior token and increments `req_gen`.
- `update()` compares `msg.req_gen == state.gens.<lane>` and silently drops stale completions (`RT-23`).
- `rig-backends` requires every async method to accept `&CancellationToken` — **no `context.Background()` equivalent anywhere in the crate** (fixes `F-12`).
- Note: active package-manager **transactions** are NOT auto-cancelled by pressing `Esc`; cancellation requires explicit confirmation warning about DB locks/half-configured state, sending `killpg(-pgid, SIGTERM)` then `SIGKILL` only on forced abort.

### 1.5 Single Unified PTY + VT Engine Data Flow (`rig-exec`)

Replaces all 4 v1 paths (`RunNonInteractiveWithAuth`, `InteractiveSession`, `tea.ExecProcess`, `runDoasWithPTY`) and eliminates `RC-1` (`F-04`, `F-05`, `F-08`, `F-09`, `F-13`, `F-14`, `F-16`):

```mermaid
flowchart LR
    UI["rig-tui (<=60 fps)<br/>TermPaneWidget + ProgressView"]
    RT["rig runtime<br/>(Effect executor, watch consumer)"]
    Pty["pty-process 0.5.4<br/>(setsid + TIOCSCTTY,<br/>initial pane cols x rows)"]
    Child["Package Manager Child<br/>(pacman / aur / apt-get / dnf5)<br/>(NO secret env; NO hardcoded COLUMNS)"]
    Reader["Dedicated OS Reader Thread<br/>read(1 MiB buf), NO Scanner limit,<br/>NO sleep(), NO UI channel send"]
    Vt["avt 0.21.0 VT Engine<br/>(reflow on resize, SGR, truecolor,<br/>5,000-row bounded scrollback,<br/>DirtyRows + Transcript)"]
    Log["Transcript Disk Sink<br/>(tracing-appender / tx log file)"]
    Side["Optional Side-Channel Reader<br/>(APT::Status-Fd via 0600 FIFO)"]
    Ext["ProgressExtractor<br/>(monotonic, keyed by PkgKey)"]
    Snap["watch::Sender<Arc<TermSnapshot>><br/>(latest viewport only; FairMutex<br/>MAX_LOCKED_READ = 65_535)"]

    Child -- "stdout/stderr" --> Pty
    Pty -- "non-blocking master fd" --> Reader
    Reader -- "raw bytes (no \\r split)" --> Vt
    Reader -- "raw stream" --> Log
    Vt -- "bounded yield lock" --> Snap
    Snap -- "coalesced dirty wake" --> RT
    RT -- "Msg::TermSnapshotReady" --> UI
    Child -. "fd 3 (APT only)" .-> Side
    Side -- "typed lines" --> Ext
    Ext -- "Msg::ProgressEvent (throttled)" --> RT
    UI -- "Effect::TermResize (TIOCSWINSZ)" --> Pty
    UI -- "Effect::TermInput (interactive keys)" --> Pty
    RT -- "killpg(-pgid, SIGTERM -> SIGKILL)" --> Child
```

**Critical execution rules:**
1. **Reader never blocks on UI (`F-05`):** No bounded `ch <- msg` to UI. `watch::Sender::send_replace` overwrites unconsumed frames with the newest coherent viewport (`RT-12`).
2. **Bounded lock hold (`research-arch-pty.md` §3.3):** Read buffer `1 MiB`; hold VT write lock for at most **`65,535` bytes (`u16::MAX`)** before yielding so bursty output cannot starve snapshot reads.
3. **No line-length ceiling (`F-16`):** Raw `read(&mut [u8])` chunks feed straight into `avt::Vt::feed_str` (UTF-8 incremental decoder via `utf8parse` or lossy boundary-preserving decoder so multi-byte UTF-8 sequences split across `read()` boundaries never corrupt!) (`RT-02`).
4. **Linux `EIO` + EOF drain (`F-09`):** Never use a 200 ms / 350 ms kill timer. On Linux, `read()` returns `EIO` when the slave closes; after `child.wait()` finishes, keep draining non-blocking until `EIO`/`Ok(0)`/`WouldBlock` (with a **silence-only** idle timeout, e.g., 2 s with zero bytes arriving, only if a detached grandchild holds the slave fd open) (`RT-04`).
5. **Dynamic resize (`F-14`):** Always initialize PTY with actual inner widget `(cols, rows)` and send `TIOCSWINSZ` + `vt.resize(cols, rows)` on every resize. **Never** set `COLUMNS` in child env (`pacman` checks `COLUMNS` before `TIOCGWINSZ`) (`RT-06`, `RT-10`).
6. **Synchronized output (`CSI ?2026h/?2026l`):** Suppress intermediate wakeups if supported by the VT adapter (safety timeout 1 s).
7. **Interactive & non-interactive share 100% of this path (`F-13`):** The only difference is whether default `--noconfirm`/`-y` flags are passed and whether the terminal pane starts expanded (`RT-05`).
8. **Bounded memory (`F-08`):** Scrollback fixed at `5,000` rows (configurable `1,000..=50,000`). Full raw transcripts stream to the per-transaction log file on disk, never into unbounded `Vec<String>` (`RT-03`).

### 1.6 Privilege Escalation, Askpass & `APT::Status-Fd` Design (Fixes `F-01`, `doas`, `sudoers`)

**Hard security invariant (`F-01`):** `RIG_SUDO_PASS` (or any env var/argv containing a password) is **permanently banned** across the entire workspace.

1. **Escalator detection & selection:** `config.privilege_escalator = "auto" | "sudo" | "doas"`. In `"auto"`, prefer `sudo` if present, else `doas`.
2. **Tier 1 — cached credentials check:** Run `sudo -n true` (or `doas -n true`) with a short timeout. If exit `0`, launch immediately without prompting.
3. **Tier 2 — Default interactive PTY authentication:** Spawn `sudo env LC_ALL=C ... <cmd>` or `doas <cmd>` directly inside the unified PTY and expand/focus the password prompt modal (or inline PTY input).
   - Works identically for **`doas(1)`** (which has **NO `-A`, NO `SUDO_ASKPASS`, and NO `-S`**!).
   - Zero plaintext password stored in `AppState` or rig's heap!
   - Handles 2FA/PAM/FIDO2/GPG/conffile prompts naturally.
4. **Tier 3 — Optional `sudo -A` askpass (when explicitly selected for non-interactive sudo-only workflows):**
   - Password entered in masked Password modal lives strictly inside `secrecy::SecretString` (`zeroize`-backed), dropped immediately after authentication completes.
   - Create a private `0700` temp directory (`tempfile::Builder`, `O_NOFOLLOW`, removed on drop).
   - Place a `0600` Unix domain socket and a tiny `0700` askpass executable inside it. The askpass helper connects to the socket, `rig-exec` verifies peer UID via **`SO_PEERCRED`**, writes the password once over the socket, closes, and zeroes memory. **Zero secret env vars.**
   - Pass only `SUDO_ASKPASS=<dir>/askpass` to the direct `sudo -A` command itself — **never** inherited by unprivileged commands.
5. **AUR Helper & `PKGBUILD` Isolation (`F-01`, `RT-18`):**
   - **Never** pass `SUDO_ASKPASS` or any askpass socket path/dir env to `yay`, `paru`, or `makepkg`!
   - Preferred v2 AUR flow: build unprivileged (`makepkg --syncdeps` or helper build phase with scrubbed env), inspect/confirm built `.pkg.tar.*`, then install strictly via `pacman -U` under `rig-exec`'s isolated privilege path. If delegating directly to `yay`/`paru`, launch them with a scrubbed env (no askpass/secret vars) so they prompt interactively in the PTY strictly when calling `sudo` themselves — `PKGBUILD` functions (`prepare()`, `build()`, `check()`, `package()`) can never read credentials from env or `/proc/<pid>/environ` (`RT-17`, `RT-18`).
6. **`sudoers` `env_reset` handling (`RT-19`):** Because `env_reset` is enabled by default, pass child locale/frontend overrides **after** `sudo` via `sudo env LC_ALL=C LANG=C DEBIAN_FRONTEND=noninteractive <cmd>` (for `pacman`, pass `--color never` explicitly when `NO_COLOR` / monochrome is active, because `pacman` ignores `NO_COLOR`!).
7. **`APT::Status-Fd` over `0600` FIFO wrapper (fixes `sudoers closefrom=3`, `RT-11`):**
   - Direct `sudo apt-get -o APT::Status-Fd=3` **fails silently** under default `sudoers` (`closefrom = 3` closes fds `>= 3` before `exec`).
   - **Design:** Create a `0700` user-owned temp dir (owned by `euid`, verified non-symlink), `mkfifo` `<dir>/status.fifo` (`0600`), open read end `O_RDONLY | O_NONBLOCK` on a dedicated side-channel task *before* spawning (so `open()` never deadlocks), then spawn:
     ```sh
     sudo env LC_ALL=C LANG=C DEBIAN_FRONTEND=noninteractive \
       sh -c '[ -p "$1" ] || exit 1; exec 3>"$1"; shift; exec "$@"' _ "$FIFO_PATH" \
       apt-get -o APT::Status-Fd=3 <args...>
     ```
   - *Security note:* The temp dir is `0700` (accessible only to the invoking user and root), preventing other local users from swapping the FIFO; `sh -c` validates `[ -p "$1" ]` before opening fd 3. Optional fallback when `sudoers` enables `closefrom_override`: direct `sudo -C 4` without the FIFO wrapper.
   - Keep `APT::Status-Fd` (NOT `Status-deb822-Fd`) because `acquire.cc:1489` only emits `dlstatus:` to `APT::Status-Fd`. Keep numeric parsing locale-invariant (APT already uses `std::locale::classic()`).

### 1.7 Lock Detection (`rig-exec::locks`)

| Scope / Manager | Lock Path(s) | Exact Read-Only Check | Handling Rule |
| :--- | :--- | :--- | :--- |
| **`rig` instance lock** | `$XDG_RUNTIME_DIR/rig.lock` | `flock(LOCK_EX \| LOCK_NB)` | **Never unlink** lockfile on release (fixes `F-23` inode race, `RT-27a`). |
| **`pacman` / `libalpm`** | `<DBPath>/db.lck` (default `/var/lib/pacman/db.lck`) | Existence check + `/proc` scan strictly for `pacman` / `libalpm` holders (Btrfs-aware mountinfo/proc-locks nuance preserved) | Report path & holder PID if found; if stale, label *possibly stale* — **never auto-delete**, never blame unrelated `dnf`/`checkupdates` (`F-23`). |
| **`apt` / `dpkg`** | `/var/lib/dpkg/lock-frontend`, `/var/lib/dpkg/lock`, `/var/cache/apt/archives/lock`, `/var/lib/apt/lists/lock` | POSIX `fcntl(F_GETLK)` read-only | Files **exist even when unlocked** — NEVER check existence alone (`RT-27b`). |
| **`dnf5` / `rpm`** | `/run/dnf/rpmtransaction.lock`, `%{_dbpath}/.rpm.lock` (`/usr/lib/sysimage/rpm/.rpm.lock` or `/var/lib/rpm/.rpm.lock`) | POSIX `fcntl(F_GETLK)` + optional TOML metadata read from DNF5 lockfile | Read-only check; never delete. |

### 1.8 `ProgressState` & `ProgressExtractor` Invariants (`no-fake-data`)

```rust
pub enum ProgressSignal {
    Determinate {
        done: u64,
        total: u64,
        bytes_done: Option<u64>,
        bytes_total: Option<u64>,
        speed_bps: Option<u64>,     // None until real samples exist
        eta_secs: Option<u64>,      // None until real steady throughput exists
    },
    Indeterminate {
        label: CompactString,       // e.g. "Waiting on pacman (no status-fd)"
    },
}

pub enum PhaseStatus { Pending, Active(ProgressSignal), Done, Failed }

pub enum PkgStep { Pending, Downloading, Unpacking, Configuring, Done, Failed }

pub struct ProgressState {
    pub phases: Vec<PhaseStep>,               // Sync -> Download -> Verify -> Install -> Hooks
    pub pkgs: BTreeMap<PkgKey, PkgStep>,      // keyed! prevents APT double-counting (F-02)
    pub finished_pkgs: u64,                   // invariant: == count(Done) <= total_pkgs
    pub total_pkgs: Option<u64>,
    pub speed_history: VecDeque<u64>,         // real 1 s byte-delta buckets only (sparkline)
    pub started_at: Instant,                  // real wall-clock elapsed time only
    pub last_observation_at: Option<Instant>, // detects stall truthfully
}
```

- **Enforced invariants (`RT-07`, `RT-08`, `RT-09`):**
  1. **Zero input bytes → zero state change** (clock advances only `elapsed`, never `done`, `pct`, `bytes`, `speed`, `eta`, or `speed_history`).
  2. **Monotonicity:** Per-package `PkgStep` never moves backwards; `finished_pkgs` is derived from distinct `PkgKey`s in `Done` state (so APT's `unpacking` + `configuring` for 6 packages yields `finished_pkgs <= 6`, **never `12/6`**!).
  3. **APT `dlstatus` caveat:** `dlstatus` reports `0.8 * bytes% + 0.2 * items%` (NOT raw bytes); label it honestly as `Download` percentage rather than inventing byte counts when total bytes aren't supplied separately.
  4. **Honest fallback for `pacman` / `dnf5` CLI:** Render `ProgressSignal::Indeterminate` (visually distinct spinner + elapsed time + live embedded VT pane showing the tool's own real progress bars). Never regex-scrape `pacman` redraw frames or CachyOS `PrettyProgressBar` PUA glyphs (`U+EE00..U+EE05`).
  5. **Real sparkline only:** Push a sample to `speed_history` only when a real byte delta arrives; if no byte-level signal exists, show an empty/flat placeholder labeled `no byte telemetry` or hide the sparkline.

### 1.9 Cache Design (`rig-backends::cache`)

Eliminates `RC-5` (`F-11` 1.7 GiB RSS), `bincode` (`RUSTSEC-2025-0141`), and `F-15` startup delay:

- **Path:** `$XDG_CACHE_HOME/rig/catalog-<distro-id>.rkyv` (dir `0700`, file `0600`). Distro-keyed so shared `$HOME` / Distrobox setups never collide (`Worth keeping`).
- **32-byte aligned header** (multiple of 16 bytes so payload starts properly aligned for `rkyv`):
  - `magic: [u8; 8]` = `b"RIGCAT02"`
  - `schema_version: u32`
  - `arch_bits_endian: u32` (reject cross-arch/endian files cleanly)
  - `payload_len: u64`
  - `flags: u32` (pinned `rkyv` feature hash)
  - `reserved: u32`
  - Followed by `SourceStamp` list inside archived root: real `(path, size_bytes, mtime_unix_ns, inode)` fingerprints (e.g., `/var/lib/pacman/local`, `/var/lib/pacman/sync/*.db`, `/var/lib/dpkg/status`, `/var/cache/apt/pkgcache.bin`) → invalidates immediately whenever an external `pacman`/`apt` command runs!
- **Read safety:** Always validate with **`rkyv::access::<ArchivedCatalog, rancor::Error>(payload)`** (`bytecheck` enabled — **never** `access_unchecked`). Any header mismatch, truncation, or validation failure returns `CacheMiss` and triggers a clean background rebuild (`RT-25`).
- **Write safety (`memmap2` `SIGBUS` / UB mitigation):** Write temp file in the **same directory**, `sync_all()`, then atomically `rename(2)` over target path so active readers retain the prior inode intact (`RT-25`). Pin `rkyv` format flags explicitly. *Note:* Benchmark `std::fs::read` into `rkyv::util::AlignedVec` vs `unsafe { Mmap::map }` in M4 — if `AlignedVec` already loads in <20 ms, prefer safe `AlignedVec` and drop `unsafe` mmap!
- **Compact single-owner memory layout:** Store string fields once inside the catalog arena; UI and search reference `PkgId(u32)`. Keep **AUR metadata (130k+ entries) lazy/on-demand** or mmap-backed instead of eagerly building 5 heap maps (target RSS **<100 MiB**, `RT-24`).
- **Small state blobs:** Human-readable JSON/JSONL for `active_run.json` & audit logs (crash recovery preserved from v1); `postcard 1.2.0` if compact binary IPC/state blobs are ever needed.

### 1.10 Search (`nucleo`) & Inline Query Grammar

- **Adapter:** Wrap `nucleo 0.5.0` behind `rig_tui::search::SearchEngine` trait (insulates against pre-1.0 API changes).
- **Model:** Store `PkgId(u32)` items inside `Injector<PkgId>` (batched `extend` on catalog load). Haystack strings contain only searchable columns (`name`, `repo`, short `desc` — omit URLs/deps to minimize `Utf32String` memory). `CaseMatching::Smart`, `Normalization::Smart`, `MultiPattern` incremental `append` fast path, `tick(10)` off the UI thread, immutable `Snapshot<PkgId>`, debounced `notify` → `Msg::SearchUpdated`.
- **Match highlights (`F-22`):** Compute matched grapheme/char indices via `nucleo_matcher::Matcher::fuzzy_indices` **only for the visible viewport rows** (~20–60 rows!) so highlight spans cost microseconds per frame (`RT-30`).
- **Inline query DSL (parsed in `rig-core`, `proptest`-verified):**
  - Free-text tokens → fuzzy match against name + description.
  - Structured filters: `repo:<name>`, `status:<installed|explicit|dep|orphan|update|foreign>`, `source:<pacman|aur|apt|dnf>`, `size:<op><bytes>` (`>`, `>=`, `<`, `<=`, `=`, parsed via canonical `rig-core::parse_bytes`, e.g., `size:>50MiB`, `size:<=10MB`), negation `-<filter>`, quoted phrases `"..."`.
  - Forgiving while typing: trailing `repo:` or `size:>` degrades harmlessly without erroring or clearing results.
- **Completions (`F-12`, M6):** `rig __complete` reads strictly from the validated local cache (zero helper/network calls, `<50 ms`, `RT-21`).

### 1.11 `Backend` Trait & `async-trait` + `Box<dyn Backend>` Decision

**Decision:** Use **`#[async_trait]`** (`async-trait 0.1.92`, proc-macro only, 0 runtime deps) + **`Box<dyn Backend>` / `Arc<dyn Backend>`**.  
*Why:* Native `async fn` in traits (AFIT) is still **not dyn-compatible** (`E0038`) on stable Rust. One heap-allocated `Box<dyn Future>` per package-manager call is negligible (operations take milliseconds to minutes), while `Box<dyn Backend>` keeps `BackendRegistry` cleanly decoupled from concrete distro crates.

```rust
#[async_trait]
pub trait Backend: Send + Sync {
    fn id(&self) -> BackendId;
    fn capabilities(&self) -> BackendCaps; // explicit flags; drives UI & docs honestly
    async fn detect(&self, cancel: &CancellationToken) -> BackendDetection;
    async fn sync_snapshot(
        &self,
        ctx: &QueryContext, // per-sync deduplicated subprocess cache (fixes F-10!)
        cancel: &CancellationToken,
    ) -> Result<BackendSnapshot, BackendError>;
    async fn inspect(&self, key: &PkgKey, cancel: &CancellationToken) -> Result<PkgDetail, BackendError>;
    async fn plan_tx(&self, req: &TxRequest, cancel: &CancellationToken) -> Result<TxPlan, BackendError>;
    fn build_tx_command(&self, plan: &TxPlan, opts: &ExecOpts) -> CommandSpec;
    fn make_progress_extractor(&self) -> Box<dyn ProgressExtractor>;
    fn check_locks(&self) -> LockStatus;
    fn protected_packages(&self, installed: &[Package]) -> BTreeSet<PkgKey>;
    fn repo_manager(&self) -> Option<&dyn RepoManager> { None }
}
```

- **`QueryContext` (`F-10`, `RT-20`):** Scoped per sync run, caching shared raw outputs (`pacman -Q*`, `pacman-conf --repo-list`, `pacman -Sl`, `expac`) so `arch` + `aur` run each subprocess **at most once**. Source scoping filters `BackendRegistry` *before* calling any provider (`--pacman` never invokes `flatpak`/`yay`/`checkupdates`).
- **`RepoManager::preview_reorder` (`F-21`, `RT-31`):** Returns `ValidationStatus::Verified` only when an actual validator (`pacman-conf`, `apt-cache policy`, etc.) succeeded; otherwise returns `ValidationStatus::Unverified`.

### 1.12 CLI, Config Schema (`xdg 3.0.0`), Error Handling, & Tracing

- **CLI (`clap 4.6.10` derive):**
  - Default (no subcommand): launch TUI (cache-first `<50 ms` first frame, `RT-22`).
  - Global flags: `--color=auto|always|never`, `--icons=auto|ascii|unicode|nerd`, `--theme=<id>`, `--reduced-motion`, `--source=<id>` (strict scoping!), `--allow-root` (container CI only; prints warning), `--config <path>`, `--version`, `--backends`.
  - M6 headless subcommands: `search`, `list`, `info`, `install`, `remove`, `upgrade`, `repos`, `__complete` (strictly cache-first, `RT-21`).
- **XDG paths (`xdg 3.0.0`):** Note v3 breaking API (`BaseDirectories::with_prefix("rig")` is infallible; lookup helpers return `Option<PathBuf>` — handle missing `$HOME` gracefully with clear error!).
  - Config: `$XDG_CONFIG_HOME/rig/config.toml`
  - Cache: `$XDG_CACHE_HOME/rig/catalog-<distro-id>.rkyv`
  - State/logs: `$XDG_STATE_HOME/rig/rig.log`, `history.jsonl`, `active_run.json`, `backups/`
  - Runtime lock: `$XDG_RUNTIME_DIR/rig.lock` (fallback to `$XDG_STATE_HOME/rig/rig.lock` if unset).
- **`config.toml` schema (all defaults conservative & honest):**
  ```toml
  theme = "tokyo-night"          # tokyo-night | catppuccin-mocha | gruvbox-dark | nord | rose-pine | kanagawa-wave | terminal
  color = "auto"                 # auto | always | never
  icons = "auto"                 # auto (ascii/unicode only) | ascii | unicode | nerd
  reduced_motion = false
  privilege_escalator = "auto"   # auto | sudo | doas
  sudo_askpass_mode = "pty"      # pty (default) | socket (sudo -A only)
  aur_helper = "auto"            # auto | paru | yay | none
  aur_eager_preload = false      # lazy by default to keep RSS <100 MiB
  scrollback_rows = 5000         # 1000..=50000
  show_terminal_pane = true      # collapsible on Progress screen
  omarchy_guard_bypass = false   # default-safe block for 00-omarchy-update-guard.hook
  ```
  *(Note: animated network telemetry HUD is **removed** from default config — fixes `F-11`.)*
- **Error handling & logging:**
  - `thiserror 2.0.21` in `rig-core`, `rig-exec`, `rig-backends`; `color-eyre 0.6.5` in `rig`.
  - `tracing 0.1.45` + `tracing-subscriber 0.3.24` (`>=0.3.20` for `RUSTSEC-2025-0055`) + `tracing-appender 0.2.6` rotating log file in `$XDG_STATE_HOME/rig/rig.log` (keep `WorkerGuard` alive until `main()` returns!). **Never** print to stdout/stderr while TUI owns the terminal.
- **Panic hook & `panic = "abort"` safety (`RT-27c`):**
  - Under `[profile.release] panic = "abort"`, **`Drop` guards do NOT execute on panic!**
  - Install a custom `std::panic::set_hook` **before** entering the TUI that: (1) executes `EndSynchronizedUpdate`, disables mouse capture, leaves alternate screen, disables raw mode (best-effort, ignoring secondary errors), (2) writes panic message + backtrace to the log file, (3) calls `color-eyre`'s panic hook to stderr.
  - Release profile: `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "debuginfo"` (retains function names for `color-eyre` backtraces while stripping full DWARF; switch to `strip = true` only if shipping separate debug symbols).

---

## 2. Final Crate Choices & Static `musl` Build Strategy

### 2.1 Approved Runtime & Dev Dependencies (`2026-12-19` Floors)

Workspace settings: **`edition = "2024"`**, **`rust-version = "1.88"`**, `resolver = "3"`.

| Crate | Floor Version | Key Features | Workspace Crate(s) | License | MSRV | Rationale / RustSec Floor |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `ratatui` | `0.30.2` | `crossterm`, `layout-cache`, `macros`, `underline-color` | `rig` | MIT | `1.88` | Modular umbrella; `default-features = false` drops `layout-cache` so re-enable explicitly. |
| `ratatui-core` | `0.1.2` | `layout-cache` | `rig-tui` | MIT | `1.88` | Decouples UI library from terminal backend. |
| `ratatui-widgets` | `0.3.2` | default | `rig-tui` | MIT | `1.88` | Standard table/block/gauge/sparkline widgets. |
| `crossterm` | `0.29.0` | `event-stream` | `rig` | MIT | `1.63` | Default backend for `ratatui 0.30.2`; provides `DEC ?2026`. |
| `tokio` | **`1.54.2`** | `rt-multi-thread`, `macros`, `sync`, `time`, `process`, `io-util`, `signal`, `fs` *(no `full`)* | `rig`, `rig-exec`, `rig-backends` | MIT | `1.85` | Patches `RUSTSEC-2026-0384`, `2026-0386`, `2025-0023`. |
| `tokio-util` | `0.7.x` *(pin on `cargo add`)* | `rt` (`CancellationToken`) | `rig`, `rig-backends`, `rig-exec` | MIT | — | Cooperative task cancellation across all backend calls (`F-12`). |
| `pty-process` | **`0.5.4`** | `async` *(only if async wait used)* | `rig-exec` | MIT | Unspec | **Replaces `portable-pty`**: 2 deps (`rustix`), Linux-only, avoids `nix ^0.28`. |
| `avt` | **`0.21.0`** | default (`std` not even required) | `rig-exec` | Apache-2.0 | `1.86` | **Primary VT choice** (justified in §2.2). |
| `nucleo` | `0.5.0` | default | `rig-tui` | **`MPL-2.0`** | Unspec | Background incremental fuzzy matcher; wrapped behind trait. Allow `MPL-2.0`. |
| `nucleo-matcher` | `0.3.1` | `unicode-casefold` | `rig-tui` | **`MPL-2.0`** | Unspec | Viewport-only `fuzzy_indices` highlighting (`F-22`). |
| `tui-input` | `0.15.6` | `default-features = false` *(pure state + custom render)* | `rig-tui` | MIT | Unspec | **Replaces `tui-textarea`**: single-line search / filter / `CONFIRM`. |
| `throbber-widgets-tui` | `0.11.1` | `default-features = false` *(no `rand`!)* | `rig-tui` | **`Zlib`** | `1.88` | Indeterminate spinners. Allow `Zlib` in `deny.toml`. |
| `tachyonfx` | `0.25.3` | optional feature (`transitions`) | `rig-tui` | MIT | Unspec | Optional, gated strictly on `!reduced_motion` & active transition. |
| `clap` | `4.6.10` | `derive` | `rig` | MIT OR Apache-2.0 | `1.85` | CLI parser (`clap_complete` optional in M6). |
| `serde` | `1.0.230` | `derive` | `rig-core`, `rig-backends`, `rig` | MIT OR Apache-2.0 | `1.71` | Config, sidecar metadata, JSONL audit logs. |
| `toml` | `1.2.3+spec-1.1.0` | default | `rig`, `rig-backends` | MIT OR Apache-2.0 | `1.85` | Config + DNF5 lockfile TOML inspection. |
| `xdg` | `3.0.0` | default (0 req deps) | `rig`, `rig-backends` | Apache-2.0 OR MIT | `1.60` | Linux XDG dirs (`with_prefix` infallible, `Option<PathBuf>` lookups). |
| `rkyv` | **`0.8.18`** | `bytecheck` *(keep ON!)* | `rig-backends` (`rig-core` derives) | MIT | `1.81` | **Replaces `bincode`**: patches 5 2026 advisories (`0001`/`0122`/`0233`–`0235`). |
| `memmap2` | **`0.9.12`** | default | `rig-backends` | MIT OR Apache-2.0 | `1.65` | Patches `RUSTSEC-2026-0186`. Atomic `rename(2)` required! |
| `postcard` | `1.2.0` | `alloc` | `rig-backends` *(if needed)* | MIT OR Apache-2.0 | `1.88` | Compact small binary blobs (optional; skip `2.0.0-rc.5`). |
| `thiserror` | `2.0.21` | default | `rig-core`, `rig-exec`, `rig-backends` | MIT OR Apache-2.0 | `1.77` | Structured library error enums. |
| `color-eyre` | `0.6.5` | default | `rig` | MIT OR Apache-2.0 | `1.65` | Top-level error/panic reporting (after terminal restore). |
| `tracing` | `0.1.45` | default | all | MIT | `1.71` | Structured diagnostics. |
| `tracing-subscriber` | **`0.3.24`** | `env-filter`, `fmt` | `rig` | MIT | `1.71` | Patches `RUSTSEC-2025-0055` (`CVE-2025-58160`). |
| `tracing-appender` | `0.2.6` | default | `rig` | MIT | `1.63` | Non-blocking file log (`WorkerGuard` held in `main()`). |
| `rustix` | **`1.1.6`** | `fs`, `process`, `pty`, `termios`, `net` | `rig-exec`, `rig-backends` | LLVM-exc / Dual | `1.65` | Patches `RUSTSEC-2026-0486`; `flock`, `fcntl(F_GETLK)`, `killpg`, `SO_PEERCRED`, `O_NOFOLLOW`. |
| `secrecy` + `zeroize` | `0.10.3` / `1.9.2` | default | `rig-exec` | Apache-2.0 OR MIT | `1.60` / `1.85` | `SecretString` for optional socket askpass (`F-01`). |
| `rayon` | `1.12.0` | default | *(transitive via `nucleo`)* | MIT OR Apache-2.0 | `1.80` | Parallel catalog indexing if needed. |
| `async-trait` | `0.1.92` | default | `rig-backends` | MIT OR Apache-2.0 | `1.71` | Enables `Box<dyn Backend>`. |
| `unicode-width` | `0.2.x` | default | `rig-tui` | MIT OR Apache-2.0 | — | Column width & CJK/wide-char clipping. |
| `insta` *(dev)* | `1.49.0` | default | `rig-tui`, `rig-exec` | Apache-2.0 | `1.66` | `TestBackend` & replay snapshots (`RT-30`). |
| `proptest` *(dev)* | `1.12.0` | default | `rig-core`, `rig-backends` | MIT OR Apache-2.0 | `1.88` | Query DSL, `parse_bytes`, progress monotonicity (`RT-07`, `RT-28`). |
| `criterion` *(dev)* | `0.8.2` | `default-features = false` | benches | Apache-2.0 OR MIT | `1.86` | VT throughput, `nucleo`, `rkyv` vs `AlignedVec` (`RT-16`). |

*(Version note: `tokio-util` and `unicode-width` exact patch pins and `compact_str`/`tempfile`/`utf8parse` exact crate versions will be resolved via `cargo add` + locked `Cargo.lock` during M0 — verify against crates.io at M0 start; do not rely on unverified patch numbers here.)*

**Explicitly banned crates (enforce in `deny.toml`):** `bincode` (`RUSTSEC-2025-0141`, literal `compile_error!`), `tui-textarea` (stalled, `ratatui ^0.29`), `tui-term 0.3.4` (`vt100 ^0.16.2` skew), `wezterm-term` (not on crates.io, GUI-heavy), `portable-pty` (stale `nix ^0.28`, 15 deps), `directories-next` (abandoned 2020), `ptyprocess` (stale `nix ^0.26`), `fuzzy-matcher` (unmaintained since 2020), `alpm`/`rust-apt` (GPL-3.0 + C/C++ ABI/musl blockers).

### 2.2 Explicit Justification: `avt 0.21.0` vs `vt100 0.18.1` vs `alacritty_terminal 0.26.0` & `pty-process` vs `portable-pty`

| Criterion | **`avt 0.21.0` (CHOSEN)** | `vt100 0.18.1` | `alacritty_terminal 0.26.0` |
| :--- | :--- | :--- | :--- |
| **Horizontal resize reflow** | **YES** (`buffer.rs:291-336`) — preserves cursor & wrapped package output when toggling pane widths! | **NO** (`grid.rs:141-143` truncates/pads lines) | **YES** (`grid/resize.rs`) |
| **SGR fidelity** | Bold, Faint, Italic, Underline, Strikethrough, Blink, Inverse; Indexed + RGB | Missing strikethrough, blink, hidden, curly/colored underline | Full production VT/SGR + `?2026` sync |
| **Required deps** | **1** (`unicode-width 0.2`), `no_std + alloc` | 4 (`itoa`, `unicode-width`, `vte`, opt) | **17** (incl. `signal-hook ^0.4`, duplicates `crossterm`'s `^0.3`!) |
| **Structured observers** | Built-in `DirtyRows`, `Transcript`, OSC 133 | `Callbacks::on_scroll` | Custom `EventListener` |
| **Custom widget cost** | ~40 lines in `rig-tui` | ~60 lines (or skewed `tui-term 0.3.4`) | ~80 lines |
| **Risk / mitigation** | Pre-1.0 API & untested against `pacman` PUA/CSI edge cases -> wrap behind `rig_exec::TerminalEmulator` trait & run M1 `criterion` + fixture replay gate! | Rejected for missing reflow | Clean drop-in fallback behind same trait if `avt` fails any real fixture test |

- **`pty-process 0.5.4` vs `portable-pty 0.9.0`:** `rig` is a Linux package manager (`pacman`/`apt`/`dnf5`), so Windows ConPTY is out of scope. `pty-process` has **2 deps** (`rustix` + opt `tokio`), released `2026-10-19`, avoids `nix ^0.28` duplication, and gives native async/non-blocking Unix fd ergonomics.

### 2.3 Static `musl` Build Strategy & CI Gates

- Targets: `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` (both Tier 2 w/ Host Tools, musl 1.2.5). Runtime dep graph has **zero C libs, zero OpenSSL, zero `ring`, zero D-Bus**.
- Note on `cargo-deny`: `cargo-deny 0.22.3` requires `rustc >= 1.95.0` to build (host has `1.100.1`), while workspace MSRV remains `1.88`.
- **`deny.toml` license allowlist:** `MIT`, `Apache-2.0`, `Apache-2.0 WITH LLVM-exception`, `BSD-2-Clause`, **`MPL-2.0`** (`nucleo`), **`Zlib`** (`throbber-widgets-tui`). Preserve `nucleo` MPL-2.0 notice in release docs/packaging.
- **Required CI pipeline:**
  1. `cargo fmt --all -- --check`
  2. `cargo clippy --workspace --all-targets -- -D warnings`
  3. `cargo test --workspace` (runs `RT-01`..`RT-31` unit/replay/snapshot/proptest suites; container tests run in podman matrix job)
  4. `cargo deny check` (advisories, licenses, bans, sources — blocks `bincode`, advisories below floor)
  5. `scripts/scan.sh` (`no-fake-data` heuristic scan) + **release binary check**: confirm default `Cargo.toml` has no `demo` feature enabled and grep release binary (`strings`) to confirm zero `DEMO DATA` / mock markers (`RT-32`)
  6. Static build: `cargo build --release --target x86_64-unknown-linux-musl` (+ `aarch64-unknown-linux-musl` via `cross`/zigbuild) + verify `ldd` reports static / non-dynamic.

---

## 3. Theme Specification (6 Truecolor Palettes + ANSI-16 `terminal`)

### 3.1 Color Depth, `NO_COLOR`, Motion, & Icon Rules

**Color-mode precedence (highest → lowest):**
1. CLI `--color=always|auto|never`
2. Config `color = "always"|"auto"|"never"`
3. `CLICOLOR_FORCE` (non-empty and `!= "0"`) → enable color
4. `NO_COLOR` (non-empty; `""` treated as unset) → **monochrome** (`Color::Reset` + `BOLD`/`DIM`/`UNDERLINED`/`REVERSED` selection; **also passes `--color never` to `pacman`!**)
5. `TERM=dumb` or unset `TERM` → monochrome
6. `CLICOLOR=0` → monochrome
7. Auto-detect once at startup: `COLORTERM` in `{"truecolor","24bit"}` (case-insensitive) → **Truecolor**; `TERM` contains `"256color"` or terminfo `>=256` → **xterm-256**; else **ANSI-16**.

**Motion (`reduced_motion`):** No ratified `NO_MOTION` standard exists. Primary controls are `config.reduced_motion = true` and `--reduced-motion`; best-effort env overrides honor `NO_MOTION` / `REDUCED_MOTION` (non-empty and not `"0"`/`"false"`) and `TERM=dumb`. When active: replace spinners with static `[busy]`/`[working]`, disable `tachyonfx`, **still update real progress bars/logs immediately on observed input**.

**Icon sets (`icons = "auto"|"ascii"|"unicode"|"nerd"`):** Reliable Nerd Font auto-detection is impossible. `"auto"` chooses **only** between `ascii` (`TERM=linux|dumb` or non-UTF-8 `LC_ALL`/`LANG`) and `unicode` (UTF-8 modern terminals). **`nerd` is explicit opt-in.**

| Role | `ascii` (auto fallback) | `unicode` (auto UTF-8) | `nerd` (opt-in) |
| :--- | :---: | :---: | :---: |
| Installed / done | `+` | `✓` | `󰄬` *(or verified NF glyph)* |
| Upgradable | `^` | `↑` | `󰚰` |
| Warning / protected | `!` | `▲` | `` |
| Failed / danger | `x` | `✗` | `󰅖` |
| Locked / foreign | `*` | `●` | `` |
| Pending phase | `o` | `○` | `○` |
| Progress bar (1/8-cell) | `[===---]` | `▏▎▍▌▋▊▉█` (U+258F..U+2588) | `▏▎▍▌▋▊▉█` |
| Sparkline (real samples) | `._-:=+*#` | `▁▂▃▄▅▆▇█` (U+2581..U+2588) | `▁▂▃▄▅▆▇█` |
| Spinner (distinct from bar) | `\| / - \` | `⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏` | `⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏` |
| Reduced-motion busy | `[busy]` | `[busy]` | `[busy]` |

*(Note: verify final Nerd Font codepoints visually in a patched-font terminal during M5 before shipping.)*

### 3.2 All 6 AA-Compliant Truecolor Palettes + Hand-Pinned `xterm-256` Fallbacks

> **Verification:** Every truecolor hex ratio is from [research-perf-ux.md §3.3–3.5](file:///home/atomic/Projects/rig-rs/docs/phase-r/research-perf-ux.md) (WCAG 2.1/2.2 `0.04045` threshold: text/status/badge `≥4.5:1` vs `bg`/`surface` and non-muted roles `≥4.5:1` vs `selection_bg`; `border_ui` & `border_focus` `≥3.0:1`). **`†`** marks a minimal HSL lightness bump or official-palette swap from raw upstream.  
> **Hand-pinned `xterm-256` indices:** Computed and verified in Python against Thomas Dickey's [`256colres.pl`](https://raw.githubusercontent.com/ThomasDickey/xterm-snapshots/master/256colres.pl) table — **ZERO surface collisions**, **ZERO `196 (#ff0000)` red snaps**, and **ZERO WCAG AA failures** (`fails=[]`) across all 6 palettes! *(Raw automated sRGB and CIEDE2000 both fail on multiple palettes; see `RESEARCH.md` §5.2.)*

#### 1. Tokyo Night (Night) — **Default** (`id = "tokyo-night"`)
*(Optional future Storm variant: `bg #24283b`, `surface #1f2335`, `text_muted #888eb0`, `border_ui #646fa1`.)*

| Role | Hex | `256` | Upstream Token / Adjustment | vs `bg`/`surf`/`sel` |
| :--- | :---: | :---: | :--- | :---: |
| `surface` | `#16161e` | `233` | `bg_dark` | — |
| `bg` | `#1a1b26` | `234` | `bg` | — |
| `surface_alt` | `#292e42` | `236` | `bg_highlight` | — |
| `selection_bg` | `#292e42` | `236` | **`bg_highlight`†** *(was `blue0 #3d59a1`, failed ALL fg!)* | — |
| `text` | `#c0caf5` | `189` | `fg` | 10.59 / 11.14 / 8.32 |
| `text_muted` | **`#7b81a7`** | `103` | **`dark5` +2.5%L†** *(was `comment #565f89`, 2.76!)* | 4.51 / 4.74 / 3.54 |
| `accent` | `#7aa2f7` | `111` | `blue` | 6.79 / 7.14 / 5.33 |
| `accent_alt` | `#bb9af7` | `141` | `magenta` | 7.39 / 7.77 / 5.81 |
| `success` | **`#73daca`** | `80` | **`green1`†** *(CVD fix: `green` vs `yellow` was ΔE₀₀=0.9!)* | 10.26 / 10.80 / 8.06 |
| `warning` | `#e0af68` | `179` | `yellow` | 8.55 / 8.99 / 6.72 |
| `danger` | `#f7768e` | `204` | `red` | 6.46 / 6.80 / 5.08 |
| `info` | `#7dcfff` | `117` | `cyan` | 9.96 / 10.48 / 7.83 |
| `selection_fg` | `#c0caf5` | `189` | `fg` | 8.32 (on `sel`) |
| `border` (deco) | `#3b4261` | `238` | `fg_gutter` | 1.74 / 1.83 |
| `border_ui` | **`#5a6594`** | `242` | **`fg_gutter` +16.0%L†** (`256`: `3.25/3.57`) | 3.03 / 3.19 |
| `border_focus` | `#7aa2f7` | `111` | `blue` | 6.79 / 7.14 |
| `repo_core` | `#7aa2f7` | `111` | `blue` | 6.79 / 7.14 / 5.33 |
| `repo_extra` | `#9ece6a` | `150` | `green` | 9.35 / 9.84 / 7.35 |
| `repo_multilib` | `#ff9e64` | `216` | `orange` | 8.40 / 8.84 / 6.60 |
| `repo_aur` | `#bb9af7` | `141` | `magenta` | 7.39 / 7.77 / 5.81 |
| `repo_thirdparty` | `#7dcfff` | `117` | `cyan` | 9.96 / 10.48 / 7.83 |

*(CVD note: `green1` vs `cyan` tritanopia ΔE₀₀ = 3.7 → SC 1.4.1 icon+label mandatory!)*

#### 2. Catppuccin Mocha (`id = "catppuccin-mocha"`)

| Role | Hex | `256` | Upstream Token / Adjustment | vs `bg`/`surf`/`sel` |
| :--- | :---: | :---: | :--- | :---: |
| `surface` / `bg` / `surface_alt` | `#181825` / `#1e1e2e` / `#313244` | `234`/`235`/`237` | `mantle` / `base` / `surface0` | — |
| `selection_bg` / `selection_fg` | `#313244` / `#cdd6f4` | `237`/`189` | **`surface0`†** *(was `surface1 #45475a`)* / `text` | 8.69 |
| `text` | `#cdd6f4` | `189` | `text` | 11.34 / 12.14 / 8.69 |
| `text_muted` | **`#9399b2`** | `146` | **`overlay2`†** *(was `overlay0 #6c7086`, 3.36)* | 5.81 / 6.22 / 4.45 |
| `accent` / `accent_alt` | `#89b4fa` / `#cba6f7` | `111`/`183` | `blue` / `mauve` | 7.79+ / 8.07+ |
| `success` | **`#94e2d5`** | `116` | **`teal`†** *(CVD fix)* | 11.01 / 11.79 / 8.44 |
| `warning` / `danger` | `#f9e2af` / `#f38ba8` | `222`/`211` | `yellow` / `red` | 12.91+ / 7.08+ |
| `info` | **`#89b4fa`** | `111` | **`blue`†** *(tritanopia ΔE₀₀=10.2 w/ `teal`)* | 7.79 / 8.34 / 5.97 |
| `border` / `border_ui` / `border_focus` | `#45475a` / **`#6c7086`** / `#b4befe` | `238`/`243`/`147` | `surface1` / **`overlay0`†** / `lavender` | `border_ui`: 3.36 / 3.59 |
| `repo_core` / `extra` / `multilib` / `aur` / `thirdparty` | `#89b4fa` / `#a6e3a1` / `#fab387` / `#cba6f7` / `#89dceb` | `111`/`114`/`216`/`183`/`116` | `blue` / `green` / `peach` / `mauve` / `sky` | All ≥5.97 on `sel` |

#### 3. Gruvbox Dark (medium) (`id = "gruvbox-dark"`)

| Role | Hex | `256` | Upstream Token / Adjustment | vs `bg`/`surf`/`sel` |
| :--- | :---: | :---: | :--- | :---: |
| `surface` / `bg` / `surface_alt` | `#1d2021` / `#282828` / `#3c3836` | `234`/`235`/`237` | `dark0_hard` / `dark0` / `dark1` | — |
| `selection_bg` / `selection_fg` | `#3c3836` / `#fbf1c7` | `237`/`230` | `dark1` / `light0` | 10.22 |
| `text` / `text_muted` | `#ebdbb2` / **`#a89984`** | `187`/`137` | `light1` / **`light4`†** *(was `gray_245`, 4.02)* | 10.75+ / 5.30+ |
| `accent` / `accent_alt` | **`#88a99c`** / **`#d58da1`** | `109`/`181` | **`bright_blue` +1.6%L†** / **`bright_purple` +1.8%L†** | 5.76 / 4.53 & 5.72 / 4.50 |
| `success` / `warning` / `info` | `#b8bb26` / `#fabd2f` / `#8ec07c` | `142`/`214`/`107` | `bright_green` / `bright_yellow` / `bright_aqua` | 7.14+ / 8.69+ / 7.01+ |
| `danger` | **`#fc7b6b`** | `209` | **`bright_red` +11.0%L†** *(was `#fb4934`, 4.29/3.37)* | 5.75 / 6.39 / 4.52 |
| `border` / `border_ui` / `border_focus` | `#504945` / **`#928374`** / `#fabd2f` | `239`/`244`/`214` | `dark2` / **`gray_245`†** / `bright_yellow` | `border_ui`: 4.02 / 4.47 |
| `repo_core` / `extra` / `multilib` / `aur` / `thirdparty` | `#88a99c` / `#b8bb26` / `#fe8019` / `#d58da1` / `#8ec07c` | `109`/`142`/`208`/`181`/`107` | adjusted `bright_blue`, `green`, `orange`, `purple`, `aqua` | All ≥4.50 on `sel` |

#### 4. Nord (`id = "nord"`)

| Role | Hex | `256` | Upstream Token / Adjustment | vs `bg`/`surf`/`sel` |
| :--- | :---: | :---: | :--- | :---: |
| `bg` / `surface` / `surface_alt` | `#2e3440` / `#3b4252` / `#434c5e` | `236`/`238`/`239` | `nord0` / `nord1` / `nord2` *(note: `surface` lighter than `bg`)* | — |
| `selection_bg` / `selection_fg` | `#434c5e` / `#eceff4` | `239`/`255` | `nord2` / `nord6` | 7.49 |
| `text` / `text_muted` | `#d8dee9` / **`#a5aebe`** | `253`/`146` | `nord4` / **`nord3` +34.0%L†** *(was `#4c566a`, 1.69!)* | 9.25 / 5.59 (4.50 `surf`) |
| `accent` / `accent_alt` | **`#8fc4d3`** / **`#cdb4c8`** | `152`/`183` | **`nord8` +1.8%L†** / **`nord15` +12.2%L†** | 6.54 / 4.52 & 6.52 / 4.50 |
| `success` / `warning` | **`#abc395`** / `#ebcb8b` | `151`/`222` | **`nord14` +2.9%L†** / `nord13` | 6.53 / 4.51 & 8.00 / 5.52 |
| `danger` / `info` | **`#dfb0b4`** / **`#a7bed4`** | `217`/`153` | **`nord11` +21.6%L†** / **`nord9` +11.2%L†** | 6.55 / 4.52 & 6.52 / 4.50 |
| `border` / `border_ui` / `border_focus` | `#4c566a` / **`#818da4`** / `#88c0d0` | `240`/`109`/`116` | `nord3` / **`nord3` +21.8%L†** / `nord8` | `border_ui`: 3.73 / 3.01 |
| `repo_core` / `extra` / `multilib` / `aur` / `thirdparty` | `#a7bed4` / `#abc395` / **`#e0b1a1`** / `#cdb4c8` / **`#9ac3c2`** | `153`/`151`/`216`/`183`/`152` | bumped `nord9`/`14`/`12`/`15`/`7` | All ≥4.50 on `sel` |

#### 5. Rosé Pine (main) (`id = "rose-pine"`)

| Role | Hex | `256` | Upstream Token / Adjustment | vs `bg`/`surf`/`sel` |
| :--- | :---: | :---: | :--- | :---: |
| `bg` / `surface` / `surface_alt` | `#191724` / `#1f1d2e` / `#26233a` | `234`/`235`/`236` | `base` / `surface` / `overlay` *(`surface` lighter than `bg`)* | — |
| `selection_bg` / `selection_fg` | `#26233a` / `#e0def4` | `236`/`189` | `overlay` / `text` | 11.51 |
| `text` / `text_muted` | `#e0def4` / **`#908caa`** | `189`/`146` | `text` / **`subtle`†** *(was `muted #6e6a86`, 3.42)* | 13.39 / 5.48 / 4.71 |
| `accent` / `accent_alt` | `#c4a7e7` / `#ebbcba` | `183`/`181` | `iris` / `rose` | 8.43+ / 10.45+ |
| `success` / `warning` / `danger` | `#9ccfd8` / `#f6c177` / `#eb6f92` | `152`/`222`/`204` | `foam` / `gold` / `love` *(best raw CVD: min 20.3 deut!)* | 10.37+ / 10.77+ / 6.07+ |
| `info` | **`#3f96b8`** | `74` | **`pine` +10.9%L†** *(was `#31748f`, 3.38)* | 5.27 / 4.92 / 4.53 |
| `border` / `border_ui` / `border_focus` | `#6e6a86` / `#6e6a86` / `#c4a7e7` | `60`/`243`/`183` | `muted` / `muted` *(256: `243` = 3.75/3.33)* / `iris` | 3.42 / 3.20 |
| `repo_core` / `extra` / `multilib` / `aur` / `thirdparty` | `#3f96b8` / `#9ccfd8` / `#f6c177` / `#c4a7e7` / `#ebbcba` | `74`/`152`/`222`/`183`/`181` | adjusted `pine`, `foam`, `gold`, `iris`, `rose` | All ≥4.53 on `sel` |

#### 6. Kanagawa (Wave) (`id = "kanagawa-wave"`)

| Role | Hex | `256` | Upstream Token / Adjustment | vs `bg`/`surf`/`sel` |
| :--- | :---: | :---: | :--- | :---: |
| `surface` / `bg` / `surface_alt` | `#181820` / `#1f1f28` / `#2a2a37` | `234`/`235`/`236` | `sumiInk1` / `sumiInk3` / `sumiInk4` | — |
| `selection_bg` / `selection_fg` | `#223249` / `#dcd7ba` | `237`/`187` | `waveBlue1` / `fujiWhite` | 8.93 |
| `text` / `text_muted` | `#dcd7ba` / **`#7d8989`** | `187`/`246` | `fujiWhite` / **`katanaGray` +4.8%L†** *(was `fujiGray`, 3.33)* | 11.26 / 4.52 |
| `accent` / `accent_alt` | `#7e9cd8` / **`#a390c1`** | `110`/`183` | `crystalBlue` / **`oniViolet` +5.0%L†** | 5.94 / 5.69 (4.52 `sel`) |
| `success` / `warning` | `#98bb6c` / `#ff9e3b` | `107`/`215` | `springGreen` / `roninYellow` | 7.52+ / 7.94+ |
| `danger` / `info` | **`#ff6569`** / **`#7fb4ca`** | `209`/`74` | **`peachRed` +1.5%L†** *(was `samuraiRed`, 3.66)* / **`springBlue`†** | 5.69 / 4.52 & 7.23 / 5.73 |
| `border` / `border_ui` / `border_focus` | `#54546d` / **`#676785`** / `#7e9cd8` | `59`/`243`/`110` | `sumiInk6` / **`sumiInk6` +8.4%L†** / `crystalBlue` | `border_ui`: 3.00 / 3.24 |
| `repo_core` / `extra` / `multilib` / `aur` / `thirdparty` | `#7e9cd8` / `#98bb6c` / `#ffa066` / `#a390c1` / `#7fb4ca` | `110`/`107`/`216`/`183`/`74` | `crystalBlue`, `springGreen`, `surimiOrange`, adj `oniViolet`, `springBlue` | All ≥4.52 on `sel` |

**Filled repo-badge pills (all 30 pills across 6 themes):** Darker layer foreground (`surface` on Tokyo Night, Catppuccin, Gruvbox, Kanagawa; `bg` on Nord `#2e3440` and Rosé Pine `#191724`) on adjusted repo accent clears **≥5.27:1** on every pill (range `5.27` Rosé Pine `core` to `11.81` Catppuccin `extra`).

#### 7. ANSI-16 `terminal` Theme (`id = "terminal"`)

- `bg`/`surface`/`surface_alt`/`text`: `Color::Reset` (inherits user terminal background & fg).
- `text_muted`: `Color::DarkGray` (secondary metadata only; critical text stays `Reset`).
- `border` / `border_focus`: `Color::DarkGray` / `Color::Blue` + `BOLD` + distinct box weight (`┃━` vs `│─`).
- `accent` / `accent_alt`: `Color::Blue` / `Color::Magenta`.
- `success` / `warning` / `danger` / `info`: `Color::Green` / `Color::Yellow` / `Color::Red` / `Color::Cyan` (always with icon + label).
- `selection_bg` / `selection_fg`: `Modifier::REVERSED` (guarantees contrast on both light and dark user schemes!).
- Repo badges: `Blue` / `Green` / `Yellow` / `Magenta` / `Cyan` bracketed tags.

---

## 4. Screen Mockups (ASCII)

> **Illustrative layout sketches only (`no-fake-data`):** Package names, versions, sizes, percentages, timestamps, and terminal output inside Sections `4.1`–`4.8` illustrate layout structure and state transitions — they are **not** captured runtime logs and must **never** be hardcoded into shipped UI code or treated as real fixtures.

### 4.1 Wide Layout (`>= 120` cols — shown at 122 cols): Install Tab

```text
┌─ rig v2 ──────────────────────────────── [1 Install]  2 Remove  3 Updates (14)  4 Repos ────── cachyos · 142,810 pkgs ─┐
│ Search: / ripgrep repo:extra                                                             [filter: 4 matches · 2.1 ms]  │
├───────────────────────────────────────────────────────────────────┬────────────────────────────────────────────────────┤
│ ST PACKAGE            VERSION       SIZE      REPO                │ ripgrep  14.1.1-1                        [extra]   │
│ ───────────────────────────────────────────────────────────────── │ ────────────────────────────────────────────────── │
│ ▸ ✓ ripgrep           14.1.1-1      6.4 MiB   [extra]             │ A search tool that combines the usability of ag    │
│   · ripgrep-all       1.0.0-2      11.8 MiB   [extra]             │ with the raw speed of grep.                        │
│   · rga-fzf           0.3.2-1       1.2 MiB   [cachyos-v3]        │                                                    │
│   · ugrep             7.3.1-1       4.9 MiB   [extra]             │ Status:     ✓ installed (explicit)                 │
│                                                                   │ Installed:  6.4 MiB   Download: 1.9 MiB            │
│                                                                   │ Maintainer: Caleb Maclennan                        │
│                                                                   │ License:    MIT, Unlicense                         │
│                                                                   │ URL:        https://github.com/BurntSushi/ripgrep  │
│                                                                   │                                                    │
│                                                                   │ Dependencies (2):                                  │
│                                                                   │   ✓ pcre2   ✓ gcc-libs                             │
│                                                                   │                                                    │
│                                                                   │ Required by: (none)                                │
│                                                                   │                                                    │
│                                                                   │ Conflicts:  (none)                                 │
├───────────────────────────────────────────────────────────────────┴────────────────────────────────────────────────────┤
│ j/k Move  Space Mark (0)  Enter Install  / Search  Tab Switch Tab  d Toggle Detail  t Theme  ? Help  q Quit            │
└────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘
```
*(Fuzzy match chars `r`,`i`,`p`,`g`,`r`,`e`,`p` styled bold+accent inside visible rows only; column widths computed from stable budget — zero scroll jitter, `F-22`. Mockup numbers above are illustrative layout sketches only — never hardcoded in code!)*

### 4.2 Medium Layout (`80..119` cols — shown at 96 cols) with Detail Overlay

```text
┌─ rig v2 ───────────── [1 Install]  2 Remove  3 Updates (14)  4 Repos ─────── cachyos ────────┐
│ Search: / ripgrep                                                        [4 matches · 2 ms]  │
├──────────────────────────────────────────────────────────────────────────────────────────────┤
│ ST PACKAGE            VERSION       SIZE      REPO           DESCRIPTION                     │
│   · ripgrep-all       1.0.0-2      11.8 MiB   [extra]        rga: ripgrep for pdf, docx...   │
│   ┌─ Detail: ripgrep 14.1.1-1 [extra] ─────────────────────────────────────── [Esc Close] ─┐ │
│   │ A search tool that combines the usability of ag with the raw speed of grep.            │ │
│   │ Status: ✓ installed (explicit)   Size: 6.4 MiB   Deps: pcre2, gcc-libs                 │ │
│   │ URL: https://github.com/BurntSushi/ripgrep                                             │ │
│   │ [i Reinstall]  [r Remove]                                         [Esc Back]           │ │
│   └────────────────────────────────────────────────────────────────────────────────────────┘ │
│   · ugrep             7.3.1-1       4.9 MiB   [extra]        Ultra fast grep with UI...      │
├──────────────────────────────────────────────────────────────────────────────────────────────┤
│ d/Esc Close Detail  i Reinstall  r Remove  j/k Scroll  ? Help                                │
└──────────────────────────────────────────────────────────────────────────────────────────────┘
```

### 4.3 Narrow Layout (`< 80` cols — shown at 64 cols)

```text
┌─ rig v2 ──────── [1] 2 3(14) 4 ──────── cachyos ─────────────┐
│ / ripgrep                                        [4 matches] │
├──────────────────────────────────────────────────────────────┤
│ ▸ ✓ ripgrep            14.1.1-1   [extra]                    │
│   · ripgrep-all        1.0.0-2    [extra]                    │
│   · rga-fzf            0.3.2-1    [cachyos-v3]               │
│   · ugrep              7.3.1-1    [extra]                    │
│                                                              │
├──────────────────────────────────────────────────────────────┤
│ Enter Act  d Detail  / Search  Tab Next  ? Help  q Quit      │
└──────────────────────────────────────────────────────────────┘
```

### 4.4 Confirm Modal (Standard + Protected-Package `CONFIRM` Variant)

```text
┌─ Confirm Remove (2 packages) ────────────────────────────────────────┐
│ ▲ PROTECTED PACKAGE WARNING                                          │
│   The following protected packages are targeted:                     │
│     • linux-cachyos (running kernel)                                 │
│     • systemd (base system)                                          │
│                                                                      │
│   Removing these packages may render your system unbootable.         │
│   Download: 0 B   Disk change: unknown (dry-run unavailable)         │
│                                                                      │
│   Type CONFIRM to enable removal:  CONF_                             │
│                                                                      │
│                     [ Cancel (Esc) ]    [ Remove (disabled) ]        │
└──────────────────────────────────────────────────────────────────────┘
```
*(When Omarchy `00-omarchy-update-guard.hook` triggers on Arch update, shows an amber guard banner explaining the block and `[b]` explicit bypass keybind. Default focus is always **Cancel** on destructive actions.)*

### 4.5 Progress Screen — Variant A: Structured (`APT::Status-Fd`)

```text
┌─ Installing 6 packages (apt-get) ──────────────────────────────────────────────────── elapsed 00:14 ─┐
│  ✓ 1. Sync    ▸ 2. Download    ○ 3. Unpack    ○ 4. Configure    ○ 5. Triggers                        │
│                                                                                                      │
│  Download (APT Status-Fd):  ████████████████████▌░░░░░░░░░░░   68.4%  (4 / 6 items)                  │
│  Overall packages:          ░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░   0 / 6 done                            │
│  Rate / ETA:                unknown (awaiting byte delta)                                            │
│                                                                                                      │
│  Recent events:                                                                                      │
│    ✓ curl         downloaded                                                                         │
│    ⠋ libcurl4t64  downloading                                                                        │
│                                                                                                      │
│ ┌─ Live Terminal (98x8) ───────────────────────────────────────────────────────── [t Collapse] ───┐  │
│ │ Get:4 http://deb.debian.org/debian stable/main amd64 libcurl4t64 amd64 8.x [384 kB]             │  │
│ │ 68% [4 libcurl4t64 210 kB/384 kB 55%]                                                           │  │
│ └─────────────────────────────────────────────────────────────────────────────────────────────────┘  │
│  t Toggle Terminal  PgUp/PgDn Scroll  c Cancel (confirms first)                                      │
└──────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

### 4.6 Progress Screen — Variant B: Honest Indeterminate (`pacman` CLI — `no-fake-data`)

```text
┌─ Upgrading system (pacman -Syu) ───────────────────────────────────────────────────── elapsed 00:23 ─┐
│  ● Working  (pacman CLI provides no structured progress stream; showing live output below)           │
│  Spinner: ⠹ working...   Speed / ETA: unknown   Finished: unknown                                    │
│                                                                                                      │
│ ┌─ Live Terminal (98x12 — avt VT, native resize/reflow) ───────────────────────── [t Collapse] ───┐  │
│ │ :: Retrieving packages...                                                                       │  │
│ │  linux-cachyos-6.x-1-x86_64    42.1 MiB  8.42 MiB/s 00:09 [----------Co o o o   ]  34%          │  │
│ │  mesa-25.x-1-x86_64            11.4 MiB  3.11 MiB/s 00:01 [################-----]  78%          │  │
│ │ (2/14) checking package integrity                         [                     ]   0%          │  │
│ └─────────────────────────────────────────────────────────────────────────────────────────────────┘  │
│  t Toggle Terminal  PgUp/PgDn Scroll  c Cancel (confirms first)                                      │
└──────────────────────────────────────────────────────────────────────────────────────────────────────┘
```
*(Zero invented overall percentage, zero regex-scraped progress bar, zero `PrettyProgressBar` parsing. The user gets pacman's real bars rendered cleanly in the live `avt` VT pane plus an honest indeterminate spinner!)*

### 4.7 Summary Screen (Success + Failure Variant)

```text
┌─ Transaction Succeeded ────────────────────────────────────────────────── 00:41 ─┐
│ ✓ Applied 6 changes:  +2 installed   ↑4 upgraded   -0 removed                    │
│   Audit log: ~/.local/state/rig/history.jsonl                                    │
│   [o Open Full Log]    [Enter Close]                                             │
└──────────────────────────────────────────────────────────────────────────────────┘

┌─ Transaction Failed (exit 1) ──────────────────────────────────────────── 00:08 ─┐
│ ✗ What failed:  pacman -S --needed ripgrep                                       │
│   Root cause:   Lock file exists at /var/lib/pacman/db.lck                       │
│                 (no active pacman process detected — possibly stale)             │
│   Last output:                                                                   │
│     error: failed to init transaction (unable to lock database)                  │
│     error: could not lock database: File exists                                  │
│   Next step:    Verify no package manager is running (`ps -C pacman`), then      │
│                 remove /var/lib/pacman/db.lck manually if stale, and press r.    │
│   [r Retry]    [o Open Full Log]    [Esc Back]                                   │
└──────────────────────────────────────────────────────────────────────────────────┘
```

### 4.8 Help Overlay (Generated From Single Keymap Registry) & Password Modal

```text
┌─ Keybindings (auto-generated from registry) ────────── [Esc Close] ─┐
│ Navigation                        Actions                           │
│   j / ↓       Move down             Enter      Primary action       │
│   k / ↑       Move up               Space      Mark / unmark        │
│   Ctrl+d/u    Half-page scroll      i / r / u  Install/Remove/Upd   │
│   g / G       Top / bottom          b          Bypass Omarchy guard │
│   Tab / h / l Switch tab/pane       t          Toggle term / theme  │
│   /           Focus search          ?          This help overlay    │
│   Esc         Back out (never quit) q          Quit (top-level)     │
└─────────────────────────────────────────────────────────────────────┘

┌─ Authentication Required (sudo -A socket) ──────────────────────────┐
│ ● Privilege escalation required to run:                             │
│     pacman -S --needed ripgrep                                      │
│   Password is sent over a private 0600 Unix socket (SO_PEERCRED).   │
│   It is NEVER placed in env vars, argv, or passed to AUR helpers.   │
│                                                                     │
│   Password: ••••••••••••••_                                         │
│                                                                     │
│                    [ Cancel (Esc) ]    [ Authenticate (Enter) ]     │
└─────────────────────────────────────────────────────────────────────┘
```
*(In default `sudo_askpass_mode = "pty"` or when `doas` is detected, authentication happens directly inside the unified PTY prompt with no password stored in `AppState`.)*

---

## 5. Changes to the Build Brief (Evidence-Backed)

Every place R1–R4 primary evidence contradicts or refines the original build brief:

| # | Area | Original Brief Assumption | Evidence-Backed Change in `DESIGN.md` | Evidence / Source |
| :---: | :--- | :--- | :--- | :--- |
| 1 | **Serialization (`bincode`)** | Evaluate `bincode` alongside `rkyv` / `postcard` | **Ban `bincode`**; use `rkyv >= 0.8.18` (`bytecheck`, header, atomic `rename(2)`) + optional `postcard 1.2.0` | `RUSTSEC-2025-0141`, `bincode 3.0.0` is `compile_error!`, 5 `rkyv` 2026 advisories |
| 2 | **Text input (`tui-textarea`)** | Use `tui-textarea` | **Replace with `tui-input 0.15.6`** (single-line; `ratatui-textarea 0.9.5` only if multi-line later) | `tui-textarea 0.7.0` stalled `2024-12-01`, pins `ratatui ^0.29` |
| 3 | **Embedded VT widget (`tui-term`)** | Use `tui-term` over `vt100` | **Custom ~40-line `TermPaneWidget`** consuming `TermSnapshot` from `avt 0.21.0` | `tui-term 0.3.4` pins `vt100 ^0.16.2` while `vt100` is `0.18.1` (`master` unreleased) |
| 4 | **VT engine (`vt100` reflow/SGR)** | Assume `vt100` suffices | **Prefer `avt 0.21.0`** (1 dep, reflows, broader SGR, `DirtyRows`/`Transcript`/OSC 133); keep `alacritty_terminal 0.26.0` as fallback | `vt100 0.18.1` truncates instead of reflowing (`grid.rs:141-143`), omits strikethrough/blink/hidden/curly |
| 5 | **PTY crate (`portable-pty`)** | Use `portable-pty` | **Replace with `pty-process 0.5.4`** (Linux-only, 2 deps, `rustix`) | `portable-pty 0.9.0` stale since `2025-02`, 15 deps, pins `nix ^0.28` |
| 6 | **Credential security (`F-01`)** | Not flagged in initial brief | **Ban `RIG_SUDO_PASS` / secret env vars**; default interactive PTY auth; optional `0700`/`0600` Unix socket + `SO_PEERCRED` + `SecretString`; strict AUR/PKGBUILD isolation | `AUDIT.md` `F-01` Critical (`runner.go:244,402-404`, `aur/provider.go:845-852`) |
| 7 | **`doas` escalation** | Assume `SUDO_ASKPASS` works for all escalators | **Interactive PTY prompt fallback** when using `doas` | `doas(1)` has NO `-A`, NO `SUDO_ASKPASS`, NO `-S` |
| 8 | **`sudoers closefrom=3` & `env_reset`** | Direct `sudo apt-get -o APT::Status-Fd=3` | **Private `0600` FIFO wrapper** + `sudo env LC_ALL=C DEBIAN_FRONTEND=noninteractive ...` | Local `man sudoers`: `closefrom` defaults to `3` and `env_reset` is ON |
| 9 | **`record.sh --sudo --statusfd` bug** | Assumed ready to capture APT fixtures | Flagged: `record.sh:42-48` runs `exec sudo apt-get ... 3>file` — loses fd 3 AND `LC_ALL=C` under default `sudoers`! Fix before M3 fixture capture. | Direct read of `.agents/skills/terminal-fixture-recorder/scripts/record.sh:39-48` |
| 10 | **Lock detection** | File-existence checks implied | `db.lck` existence + stale PID check (never auto-delete); **`fcntl(F_GETLK)`** for `apt`/`dpkg`/`dnf5`/`rpm` | `debsystem.cc:132-177`: APT lockfiles exist when unlocked |
| 11 | **`pacman` `NO_COLOR`, `COLUMNS`, PUA glyphs** | Assumed `pacman` honors `NO_COLOR` | Explicitly pass `--color never` when `NO_COLOR`/monochrome; never hardcode `COLUMNS`; don't parse CachyOS `PrettyProgressBar` (`U+EE00..U+EE05`) | Upstream `pacman` source (zero `NO_COLOR` refs), `util.c:227-254`, local `man pacman.conf` |
| 12 | **Fedora `dnf5daemon-server`** | CLI-only wrapping for Fedora | Keep PTY default for M3; note **`dnf5daemon-server` D-Bus (`zbus 6.7.0`)** as zero-FFI typed progress option for M5+ | `dnf5daemon-server/dbus.hpp` (`org.rpm.dnf.v0.*`) |
| 13 | **Optimistic tx contract (`F-03`)** | Not flagged in initial brief | Typed `AppliedChange { op: TxOp, key: PkgKey }` + producer-to-consumer tests (no synthetic fixture strings!) | `AUDIT.md` `F-03` Critical (`update_tx.go:838-861` vs `app_test.go:1530`) |
| 14 | **Idle CPU & RSS (`F-11`)** | Not measured in initial brief | **Drop default animated network HUD**; lazy AUR metadata; single-owner `Catalog` (<100 MiB target) | Measured v1: `9.20–11.29%` idle CPU (vs `0.00%` `NO_COLOR`) & `1.70–1.76 GiB` RSS |
| 15 | **Startup & completion latency (`F-12`, `F-15`)** | Not measured in initial brief | Cache-first `<50 ms` TUI first frame (async `ListRepos`) + cache-first `<50 ms` completions with `CancellationToken` | Measured v1: `1.08–1.22 s` blank startup, `4.67–4.83 s` `__complete remove` |
| 16 | **Palettes: Kanagawa + AA/CVD fixes** | 5 palettes w/ raw official hexes (`rust-tui-conventions`) | Add **Kanagawa (Wave)** (6th truecolor + ANSI-16 = 7), default **Tokyo Night (Night)**, fix `selection_bg` (`blue0` -> `bg_highlight`), `text_muted` on ALL 6, `success = green1` CVD fix, hand-pinned `xterm-256` | `research-perf-ux.md` §3 + Python verification (`fails=[]` in 256-color) |
| 17 | **`NO_MOTION` & Nerd Font detection** | Treat `NO_MOTION` like `NO_COLOR`; auto-detect Nerd Fonts | Treat `config`/`--reduced-motion` as primary (`NO_MOTION` best-effort); auto-detect **only `ascii`/`unicode`**, keep `nerd` opt-in | No universal `NO_MOTION` standard; no reliable PTY font query |
| 18 | **Synchronized output (`DEC ?2026`)** | Not explicitly mandated | Wrap `terminal.draw()` in `crossterm::{Begin,End}SynchronizedUpdate` + guaranteed `ESU` in panic hook | Verified in Ghostty, Alacritty >=0.13, Konsole, GNOME VTE, foot, Kitty, WezTerm |
| 19 | **Edition, MSRV, `panic = "abort"`, licenses** | Unspecified exact floors | `edition = "2024"`, `rust-version = "1.88"`, panic-hook terminal restore (since `Drop` skips on abort), `strip = "debuginfo"`, allow `MPL-2.0` + `Zlib`, enforce 2025–2026 RustSec floors | `research-crates.md` §§2–6 |
| 20 | **Local toolchain gaps** | Assumed `podman` & `musl` available | `podman`, `x86_64/aarch64-unknown-linux-musl`, `musl-gcc`, `cross`, `zig`, `cargo-deny`, `cargo-audit` are all **missing** locally — list setup in M0! | Local host checks in `AUDIT.md` & `research-crates.md` §1 |

*(Also refined from R1/R2: `H-01` = 22 regexes not ~25; `H-06` interactive caps `res.Lines` at 1,000; `H-07` 200 ms non-int / 350 ms int; `H-09` interactive resizes dynamically; `H-11` HUD dot used `OSC 4` truecolor blend.)*

---

## 6. M0–M6 Execution Readiness & Open Decisions

### 6.1 Milestone Readiness & Regression Gate Mapping

| Milestone | Scope | Key Regression Tests (`PROBLEM-ANALYSIS.md` §6) | External Prerequisite |
| :---: | :--- | :--- | :--- |
| **M0** | Workspace scaffold (`5 crates`), `deny.toml`, CI, `rig-core` types, `rkyv` header/validation, panic hook, `flock` | `RT-25`, `RT-27` (a, c), `RT-28`, `RT-32` | Install `x86_64-unknown-linux-musl`, `cargo-deny 0.22.3`, `cargo-audit 0.23.0` |
| **M1** | `rig-exec` unified PTY (`pty-process` + `avt` behind trait), `EIO` drain, `FairMutex`, `TermSnapshot`, `Elevator`, `no-fake-data` progress | `RT-01`..`RT-06`, `RT-08` (unit), `RT-09`, `RT-12`, `RT-13`, `RT-17`, `RT-19`, `RT-26` (exec side) | Record real `pacman` fixtures via `record.sh` (non-destructive or user-run) |
| **M2** | `rig-backends` Arch (`pacman` + `expac` + `checkupdates` + `QueryContext`) + isolated `aur` (`PKGBUILD` scrubbed!) | `RT-10`, `RT-18`, `RT-20` (+ `criterion` check on `avt` vs `vt100`/`alacritty_terminal`) | User-recorded Arch/AUR install/upgrade/failure fixtures |
| **M3** | `apt` (`APT::Status-Fd` FIFO wrapper, `fcntl(F_GETLK)`, repo dedup) + `dnf5` (PTY CLI) | `RT-07`, `RT-08` (APT), `RT-11`, `RT-27` (b), `RT-31` | **`podman`** installed + fix `record.sh` (`closefrom=3`/`env_reset`) + capture real Debian/Ubuntu/Fedora fixtures |
| **M4** | `rig-tui` pure TEA, `nucleo` search + highlights, 6+1 themes + pinned 256, 3 breakpoints, `DEC ?2026`, async startup, RSS check | `RT-14`..`RT-16`, `RT-22`..`RT-24`, `RT-26`, `RT-29`, `RT-30` | Warm Arch catalog snapshot |
| **M5** | Polish, `dnf5daemon-server` (`zbus`) evaluation, accessibility/CVD pass, Nerd Font glyph check, `aarch64` static build | `RT-24`, `RT-29`..`RT-31` (full matrix) | `podman` + `cross` / `cargo-zigbuild` |
| **M6** | Headless CLI (`search`/`list`/`info`/`install`/`remove`/`upgrade`/`repos`), cache-first `__complete`, final release binary audit | `RT-21`, `RT-32` | CI release workflow |

### 6.2 Open Decisions Requiring User Approval Before M0

| ID | Decision | Options | Recommended Default | Impact if Changed |
| :---: | :--- | :--- | :--- | :--- |
| **`D-01`** | Embedded VT crate | (A) `avt 0.21.0` + ~40-line adapter · (B) `alacritty_terminal 0.26.0` · (C) `vt100 0.18.1` (no reflow) | **(A) `avt 0.21.0`** (with `alacritty_terminal` fallback behind trait) | `(B)` adds 16 deps + duplicate `signal-hook`; `(C)` loses resize reflow & SGR attrs |
| **`D-02`** | `APT::Status-Fd` privilege pass-through | (A) `0600` FIFO inside `0700` dir + `sudo env sh -c` · (B) require `sudo -C 4` (`closefrom_override`) | **(A) FIFO wrapper** (supports optional `(B)` if configured) | `(B)` fails out-of-the-box on stock Debian/Ubuntu `sudoers` |
| **`D-03`** | Fedora `dnf5` progress path (M3 vs M5) | (A) PTY CLI first (M3), `dnf5daemon-server` via `zbus` optional in M5+ · (B) `zbus` from day one | **(A) PTY first, `zbus` M5+** | `(B)` requires daemon enabled on target Fedora systems |
| **`D-04`** | `doas` auth & `sudo -A` mode | (A) Interactive PTY default (supports `sudo` & `doas`), optional `0600` Unix socket `sudo -A` · (B) PTY only (no Password modal) | **(A) PTY default + optional socket `sudo -A`** | `(B)` simplifies `rig-exec` further and eliminates `secrecy`/`zeroize` |
| **`D-05`** | Ship Kanagawa (Wave) as 6th truecolor palette? | (A) Yes (6 truecolor + ANSI-16 = 7) · (B) No (5 truecolor + ANSI-16 per `rust-tui-conventions`) | **(A) Yes** (already AA- & 256-verified) | Minor doc/palette count update |
| **`D-06`** | Local tooling install | Install `podman` (rootless), `x86_64-unknown-linux-musl`, `cargo-deny 0.22.3`, `cargo-audit 0.23.0` (and optionally `aarch64` cross/zigbuild)? | **Approve install** (required for M0 CI & M3 container tests) | Without `podman`, M3/M5 APT/DNF tests remain `UNVERIFIED` |
| **`D-07`** | Real fixture recording | Approve fixing `.agents/skills/terminal-fixture-recorder/scripts/record.sh` (`closefrom=3`/`env_reset`) and recording small Arch/Debian/Fedora fixtures (user runs privileged commands) | **Yes** | Blocks `RT-01`/`RT-07`/`RT-11` real-output replay |
| **`D-08`** | Default animated network telemetry HUD | (A) Remove entirely (save 9–11% CPU) · (B) Replace with manual/static connectivity check | **(A) Remove** (or defer `(B)` to M5+) | Keeping animation violates ~0% idle CPU target |
| **`D-09`** | AUR default strategy | (A) Lazy metadata (no 130k eager heap preload) + scrubbed helper/split `makepkg` + `pacman -U` · (B) Keep eager preload via mmap | **(A) Lazy + isolated `pacman -U`** | `(B)` risks blowing <100 MiB RSS target unless fully mmap'd |
| **`D-10`** | Release `strip` setting | (A) `strip = "debuginfo"` (readable `color-eyre` function names) · (B) `strip = true` (smaller binary, hex backtraces) | **(A) `strip = "debuginfo"`** | Minor binary size increase vs readable crash reports |
