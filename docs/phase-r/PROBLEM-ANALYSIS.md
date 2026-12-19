# Phase R2: Root-Cause Problem Analysis — `rig` v1 to `rig` v2

> **Audited baseline:** `white-wolf-err/rig` @ `2f290c2d8f4a6d38c53ed586635d888c506af824` (local clone: [rig-v1](file:///home/atomic/Projects/rig-rs/.scratch/rig-v1))  
> **Inputs:** [AUDIT.md](file:///home/atomic/Projects/rig-rs/docs/phase-r/AUDIT.md), direct spot-checks of `.scratch/rig-v1`, [research-crates.md](file:///home/atomic/Projects/rig-rs/docs/phase-r/research-crates.md), [research-arch-pty.md](file:///home/atomic/Projects/rig-rs/docs/phase-r/research-arch-pty.md), and [research-perf-ux.md](file:///home/atomic/Projects/rig-rs/docs/phase-r/research-perf-ux.md)  
> **Verification date:** `2026-12-19`  
> **Honesty boundary:** No live package installs/upgrades/removals were run (non-destructive audit, no `sudo`). `podman` is absent on this CachyOS host, so `apt`, `dnf`, `zypper`, `apk`, and `snap` runtime behaviors are static-analysis only. `pprof` CPU/heap profiling and `musl` cross-compilation were not run. Every claim below distinguishes **Code Read** vs **Runtime Measured** vs **Unverified**.

---

## 1. Executive Summary

All **12 initial hypotheses** from the build brief were tested against `rig` v1 source code and non-destructive runtime measurements: **7 CONFIRMED**, **5 REFINED**, and **0 REFUTED**. The audit uncovered **11 additional defects** (`F-01`, `F-03`, `F-11`, `F-12`, `F-15`, `F-16`, `F-17`, `F-18`, `F-21`, `F-22`, `F-23`), bringing the total to **23 findings** (**3 Critical**, **12 High**, **7 Medium**, **1 Low**).

Two newly discovered **Critical** findings are at least as serious as any initial hypothesis:
- **`F-01` (Security):** Plaintext `RIG_SUDO_PASS` is exported into child process environments, including unprivileged `yay`/`paru` runs that execute arbitrary `PKGBUILD` shell functions.
- **`F-03` (Correctness):** `applyOptimisticTxOutcome` expects `-`/`+`/`~` prefixes while all producers emit `<action>:<name>`, silently dropping post-transaction optimistic updates — **masked by a synthetic unit-test fixture** (`[]string{"-beta"}`).

Rather than patching 23 symptoms individually, every defect collapses into **8 structural root-cause clusters (`RC-1` through `RC-8`)**, each eliminated by a specific `rig` v2 architectural invariant and guarded by **32 concrete regression tests (`RT-01` through `RT-32`)** mapped to milestones `M0`–`M6`.

---

## 2. Hypothesis Verdict Matrix (Build Brief Section 3 — 12 of 12)

| # | Brief Hypothesis | Verdict | Finding | Verification Method | Exact Correction / Evidence Summary |
| --- | --- | --- | --- | --- | --- |
| H-01 | PTY output split on `\r`/`\n`, ANSI-stripped, ~25 per-line regexes; redraw frames become "lines" | **REFINED** | `F-04` | Code read | **22 total regexes** (20 in `internal/runner/progress.go:41-63` + 2 in `internal/cli/exec.go:397-400`), not ~25. Split/strip logic confirmed at `internal/runner/runner.go:800-831`. |
| H-02 | No real progress bar in UI; only `Installed: 3/10` + raw log tail; download bytes/speed/ETA never parsed | **CONFIRMED** | `F-06` | Code read | Zero `bubbles.*progress` references; `internal/ui/modals/progress.go:79-97` renders counters + spinner + 18-line tail only; `ProgressEvent` (`progress.go:31-39`) has no byte/speed/ETA fields; pacman invoked with `--noprogressbar` (`arch/provider.go:521,538,555,573,591,760`). |
| H-03 | PTY reader sends directly to UI channel (`ch <- msg`, buf 256); busy UI stalls reader/PTY/child | **CONFIRMED** | `F-05` | Code read | `ch := make(chan tea.Msg, 256)` (`update_tx.go:511`); blocking `ch <- txProgressMsg{ev: ev}` (`update_tx.go:529`); `waitProgressCmd` only re-arms while `m.modal == ModalProgress` (`update.go:316-321`). |
| H-04 | Every parsed event triggers full `Update` + `View` (hundreds/sec during bar redraws) | **CONFIRMED** | `F-07` | Code read *(live rate unverified)* | `waitProgressCmd` drains 1 msg/cycle (`update_tx.go:759-767`); `m.uiGen++` executes unconditionally before `txProgressMsg` (`update.go:134`), busting `bodyRenderKey`. Live burst FPS **not measured** (no podman / no mutation). |
| H-05 | Progress counter double-counts on `apt` (`Unpacking` + `Setting up`) and can exceed total | **CONFIRMED** | `F-02` | Code read *(live APT unverified)* | `rePkgStepPlain` (`progress.go:44,134-151`) maps both `unpacking` and `setting up` to `"installing"` with `Current: 0`; `emit(ev)` fires without `seenApplied` dedup (`runner.go:638-650`); `m.progress.Processed++` has no clamp or monotonicity check (`update_tx.go:738-749`). |
| H-06 | Full output unbounded in memory; UI log pane capped at 500 entries filled with redraw frames | **REFINED** | `F-08` | Code read | Non-interactive `res.Lines` is unbounded (`runner.go:636`) and UI `RawLines` caps at 500 (`update_tx.go:712-715`). **Refinement:** `InteractiveSession` caps `res.Lines` at **1,000** (`interactive.go:654-657`) with 5,000-row VT scrollback (`interactive.go:92`), though `captureLines` (`interactive.go:636`) still splits on `\r`. |
| H-07 | After process exit, 200 ms timer force-closes PTY reader, dropping trailing output | **REFINED** | `F-09` | Code read *(drop rate unverified)* | Non-interactive uses **200 ms** (`runner.go:696`); **Refinement:** `InteractiveSession` uses a separate **350 ms** timer (`interactive.go:540`). Both close master fd and wait on `<-readDone`. |
| H-08 | Two different execution engines: regex path for non-interactive, VT-emulator path for interactive | **CONFIRMED** | `F-13` | Code read | Both confirmed (`runner.go:459-746`, `interactive.go:38-698`) **plus 2 additional paths**: `tea.ExecProcess` fallback (`update_tx.go:700-708`) and `runDoasWithPTY` (`backend/doas_linux.go:19-119`) = **4 paths total**. |
| H-09 | Fixed 100×32 PTY regardless of pane size | **REFINED** | `F-14` | Code read | `openPTY()` hardcodes `(100, 32)` (`pty_linux.go:15-17`), used by non-interactive runner (`runner.go:134,529`) and `doas` validator. **Refinement:** `InteractiveSession` passes dynamic `(cols, rows)` and forwards `resizePTY` (`interactive.go:85,146-164,443`). |
| H-10 | Listing installed runs 8+ sequential subprocesses; `pacman -Sl` runs in >=3 places | **CONFIRMED** | `F-10` | Code read + Runtime measured | `arch.ListInstalled` (`arch/provider.go:223-307`) runs **10 sequential subprocesses**; `pacman -Sl` at 3 sites (`150, 312, 819`). Measured via PATH shim: `rig search --pacman ripgrep` spawned **26 subprocesses** (3.86–5.06 s); `rig list --installed --pacman` spawned **18** (5.69–5.81 s). |
| H-11 | Colors limited to ANSI 0–15 by explicit "never hardcode hex" rule | **REFINED** | `F-19` | Code read | `AGENTS.md:85` and `ui/theme/theme.go:168-188` restrict views/modals strictly to ANSI 0–15. **Refinement:** the header network HUD dot queries `OSC 4` (`app/netstatus.go:191-195`) and computes truecolor blends (`components/netstatus.go:144-147,237-249`) with zero hardcoded hex. |
| H-12 | ~42k lines Go across 8 backends, 4 layouts, 4 completions, network HUD, history/audit | **CONFIRMED** | `F-20` | Measured (file/LOC walk) | **41,923 total LOC** across 111 `.go` files (31,655 non-test + 10,268 test; 32.44% ratio), spanning 8 backends, 4 layouts, 4 shell completions (`completions/`: 489 lines), net HUD (1,877 LOC), history/audit (1,064 LOC). |

**Verdict totals:** `7 CONFIRMED` · `5 REFINED` · `0 REFUTED` (12/12 accounted for).

---

## 3. Newly Discovered Problems Matrix (11 Findings Missed by Initial Brief)

| ID | Severity | Cluster | Summary | Verification Method | Key Evidence |
| --- | --- | --- | --- | --- | --- |
| `F-01` | **Critical** | RC-3 | Plaintext `RIG_SUDO_PASS` exported to child env incl. unprivileged `yay`/`paru`/PKGBUILDs | Code read | `runner.go:244,402-404`, `aur/provider.go:845-852,873-880`, `helpers.go:261,304`, `model.go:154` |
| `F-03` | **Critical** | RC-6 | `applyOptimisticTxOutcome` expects `-`/`+`/`~`, producers emit `<action>:<name>`; masked by synthetic test | Code read | `runner.go:639`, `interactive.go:660`, `update.go:493`, `update_tx.go:838-861`, `app_test.go:1530` |
| `F-11` | **High** | RC-2, RC-5 | **9.20%–11.29% idle CPU** (anim ON vs 0.00% under `NO_COLOR=1`) and **1.70–1.76 GiB RSS** for 48.8 MiB disk cache | Runtime measured + Code read *(per-fn split unverified)* | `config.go:147-155`, `netstatus/machine.go:24`, `components/netstatus.go:244`, `app/view.go:95-128`; PTY idle probe |
| `F-12` | **High** | RC-4 | `rig __complete remove ''` takes **4.67–4.83 s** (13 subprocesses); `aur.HasPackage` drops `1800ms` ctx | Runtime measured + Code read | `cli/complete.go:477-492`, `aur/provider.go:166`; shim run |
| `F-15` | **High** | RC-4 | TUI blocks **1.08–1.22 s** before first byte due to synchronous `repoMgr.ListRepos(context.Background())` | Runtime measured + Code read | `cmd/rig/main.go:163-166`; `rig repos list` = 1,255.1 ms (5 subprocesses) |
| `F-16` | **High** | RC-1 | Silent output loss on lines >256 KiB (`scanner.Err()` unchecked); interactive caps lines at 8 KiB | Code read | `runner.go:801-810`, `interactive.go:643` |
| `F-17` | **Medium** | RC-2 | Data race: `runRemoveSearchCmd` closure reads mutable `*Model` fields on background goroutine | Code read *(`go test -race` didn't trigger interleaving)* | `update_sync.go:406-437` vs snapshotted `runInstallSearchCmd` (`398-402`) |
| `F-18` | **Medium** | RC-2 | Sync index rebuild on UI thread, full-catalog scan inside `View()`, `bodyHeight` renders chrome, unpooled slabs, `Viewport(0)` on `j`/`k` | Code read | `update_sync.go:303-318`, `layout_variants.go:295-301`, `model.go:841-845`, `search/matcher.go:123`, `update_tx.go:663-670` |
| `F-21` | **Medium** | RC-8 | Cross-distro drift: hardcoded `Validated: true`, APK kernel gap, Zypper rollback stubs, DNF/Zypper `DryRun`, 4 conflicting byte parsers, APT `seen[name]` bug | Code read *(live non-Arch unverified)* | `apt/provider.go:581`, `dnf/provider.go:240-276,576`, `zypper/provider.go:243-278,502,521-527`, `apk/provider.go:346-353,388`, `flatpak/provider.go:477`, `apt/parsers.go:69-79` |
| `F-22` | **Medium** | RC-7 | UX defects: unused `Match.Positions`, scroll column jitter, fixed `repoW=10`, `repos.go` ignores width/height, hardcoded help drift | Code read | `search/matcher.go:138-148`, `views/install.go:110-114,140`, `views/repos.go:50-55,101-120`, `modals/overlays.go:428-449` |
| `F-23` | **Low** | RC-2, RC-3, RC-4, RC-6 | Flock unlink race, 150 ms `os.Exit`, stale `db.lck` fallback, `vercmp` loop, ignored `config.Save`, `context.Background()`, dead/dup askpass, 3× `reconcileInstalledStatus`, `backend/arch` import leak, 0 tests in `appmeta`/`theme`/`views`, 30 ms sleep in reader | Code read | `main.go:245,396`, `lock.go:41`, `aur/provider.go:573`, `update_keys.go:117,502,514`, `arch/provider.go:634`, `runner.go:204-218,658`, `helpers.go:297-310` |

---

## 4. Root-Cause Dependency & Grouping Diagram

```mermaid
flowchart TD
    subgraph Causes["8 Shared Root-Cause Clusters"]
        RC1["RC-1: Prose-Parsing & Split-Brain PTY Model"]
        RC2["RC-2: Push-Per-Event Loop, Always-On Tick & UI-Thread Work"]
        RC3["RC-3: Env-Var Credential Passing & No Isolation"]
        RC4["RC-4: Uncached, Unscoped Subprocess Storms"]
        RC5["RC-5: 5x Replicated Heap Catalog Representation"]
        RC6["RC-6: Stringly-Typed Contracts & Synthetic Test Masking"]
        RC7["RC-7: ANSI-16 Policy & Ad-Hoc Per-View Rendering"]
        RC8["RC-8: Horizontal Scope Ahead of Core Verification"]
    end

    subgraph Findings["23 Audit Findings"]
        G1["F-04, F-06, F-08, F-09, F-13, F-14, F-16"]
        G2["F-02 (double-count & non-monotonic)"]
        G3["F-05, F-07, F-17, F-18"]
        G4["F-11 (9-11% idle CPU & 1.7 GiB RSS)"]
        G5["F-01 (RIG_SUDO_PASS leak)"]
        G6["F-10, F-12, F-15"]
        G7["F-03 (silent prefix drop)"]
        G8["F-19, F-22"]
        G9["F-20, F-21"]
        G10["F-23 (misc reliability, dup, test gaps)"]
    end

    subgraph Impact["User-Visible Failure Modes"]
        I1["Security Exposure & Data/State Loss"]
        I2["Dishonest / Broken Progress & Stalled Transactions"]
        I3["High Latency, Idle CPU Drain & 1.7 GiB RAM"]
        I4["Visual Defects & Cross-Distro Drift"]
    end

    RC1 --> G1
    RC1 --> G2
    RC6 --> G2
    RC2 --> G3
    RC2 --> G4
    RC5 --> G4
    RC3 --> G5
    RC4 --> G6
    RC6 --> G7
    RC7 --> G8
    RC8 --> G9
    RC2 -.-> G10
    RC3 -.-> G10
    RC4 -.-> G10
    RC6 -.-> G10

    G5 --> I1
    G7 --> I1
    G1 --> I2
    G2 --> I2
    G3 --> I2
    G3 --> I3
    G4 --> I3
    G6 --> I3
    G8 --> I4
    G9 --> I4
    G10 --> I1
    G10 --> I4
```

---

## 5. Deep Analysis by Root-Cause Cluster

---

### RC-1: Prose-Parsing & Split-Brain PTY Execution Model
**Grouped findings:** `F-04` (H-01, High, **REFINED**), `F-06` (H-02, High, **CONFIRMED**), `F-02` (H-05, Critical, **CONFIRMED** — shares contract root with RC-6), `F-08` (H-06, High, **REFINED**), `F-09` (H-07, High, **REFINED**), `F-13` (H-08, High, **CONFIRMED**), `F-14` (H-09, Medium, **REFINED**), `F-16` (New, High, **CONFIRMED**).

#### 1. Structural Root Cause
`rig` v1 tried to convert stateful, cursor-addressed terminal byte streams (progress bars using `\r`, CSI cursor-up/down in `pacman` parallel downloads, ANSI styling) into flat, ANSI-stripped text lines using `bufio.Scanner`, then recover structured progress using **22 stateless prose regexes**. When that model broke for interactive prompts, the repo bolted `InteractiveSession` (`charm.land/cvt`) alongside the original runner instead of unifying on one VT engine — leaving **4 separate PTY/exec paths** (`RunNonInteractiveWithAuth`, `InteractiveSession`, `tea.ExecProcess`, `runDoasWithPTY`) with inconsistent sizing, line caps, close timers, and error handling. Worse, `bufio.Scanner`'s hard token limit silently drops errors, `res.Lines` grows unboundedly, and the fixed 200 ms / 350 ms post-exit close timers guess when the PTY has drained instead of waiting for `EIO`/`EOF`.

#### 2. Evidence (Code Read vs Runtime)
- **Code read — `\r`/`\n` splitting, silent 256 KiB death, 22 regexes (`F-04`, `F-16`):**
  - `internal/runner/runner.go:800-831`: `scanOutput` configures `scanner.Buffer(make([]byte, 0, 16*1024), 256*1024)` with `scanLinesOrCR` splitting on `b == '\n' || b == '\r'`, calls `strings.TrimSpace(ansi.Strip(scanner.Text()))`, and **never checks `scanner.Err()`**.
  - `internal/runner/progress.go:41-63`: 20 compiled regexes (7 progress/phase/download + 13 summary size regexes); `internal/cli/exec.go:397-400`: 2 more (`reAptCounts`, `reDnfAction`).
  - `internal/runner/interactive.go:643`: `if acc.Len() < 8192` silently truncates lines >8 KiB in `res.Lines`.
- **Code read — missing progress bar & `--noprogressbar` (`F-06`):**
  - `internal/ui/modals/progress.go:79-97`: renders text counters only (`"%s: %d/%d"`, `"Downloaded: %d/%d"`, `"Hooks: %d/%d"`), spinner, and 18-line tail. `ProgressEvent` (`progress.go:31-39`) has no byte/speed/ETA fields.
  - `internal/backend/arch/provider.go:521,538,555,573,591,760`: passes `--noprogressbar` to `pacman`.
- **Code read — APT double-counting & non-monotonic counter (`F-02`):**
  - `internal/runner/progress.go:44,134-151`: `rePkgStepPlain` maps both `"unpacking"` and `"setting up"` to `act = "installing"` with `Current: 0, Total: 0`.
  - `internal/runner/runner.go:638-650`: `seenApplied` deduplicates `res.AppliedPackages`, **not** `emit(ev)`.
  - `internal/app/update_tx.go:738-749`: `if ev.Current > 0 { m.progress.Processed = ev.Current } else { m.progress.Processed++ }` — no per-package dedup, no clamp to `TotalPackages` (contrast with `Downloaded` clamped at `735-737`), no monotonicity check.
- **Code read — unbounded buffer vs redraw-polluted caps (`F-08`):**
  - `internal/runner/runner.go:636`: `res.Lines = append(res.Lines, line)` (unbounded).
  - `internal/app/update_tx.go:712-715`: `RawLines` capped at `500`.
  - `internal/runner/interactive.go:654-657,92`: `res.Lines` capped at `1000` (still `\r`-split at `636`); VT scrollback capped at `5000`.
- **Code read — arbitrary post-exit timers (`F-09`):**
  - `internal/runner/runner.go:696`: `case <-time.After(200 * time.Millisecond): _ = reader.Close(); <-readDone`.
  - `internal/runner/interactive.go:540`: `case <-time.After(350 * time.Millisecond): s.clearMaster(master); <-readDone`.
- **Code read — 4 execution engines & fixed PTY size (`F-13`, `F-14`):**
  - `runner.go:459-746`, `interactive.go:38-698`, `update_tx.go:700-708`, `backend/doas_linux.go:19-119` (matches raw `"password"` substring at line `87`, unbounded `ptyBuf` at line `85`).
  - `internal/runner/pty_linux.go:15-17`: `openPTY()` hardcodes `openPTYWithSize(100, 32)`; interactive path dynamically passes `(cols, rows)` and calls `resizePTY` (`interactive.go:85,146-164,443`).
- **Not verified at runtime:** Live APT double-counting, trailing-output drop frequency, and live redraw burst volume (`podman` absent; host mutation forbidden).

#### 3. User-Visible Manifestation
- Installing 6 packages on Debian/Ubuntu displays `Installed: 12/6` (or climbs past 100%); multi-step transactions jump backwards.
- Downloads show no progress bar, no bytes transferred, no throughput, and no ETA — just a spinner and scrolling text.
- Redraw frames flood the 500-entry UI log tail and displace actual warnings/errors; long upgrades grow `res.Lines` without bound.
- Output exceeding 256 KiB without `\r`/`\n` silently terminates parsing for the remainder of the transaction.
- Slow-draining final error summaries or hook output get truncated when the 200 ms / 350 ms timer fires.
- Non-interactive panes wrap/clip at 100×32 regardless of actual terminal size; behavior diverges unpredictably across the 4 engines.

#### 4. Eliminating `rig` v2 Design Change
Replace all 4 engines and all 22 prose regexes with **one unified PTY + VT engine** (`rig-exec`) plus **orthogonal machine-readable status channels**:
1. **Single PTY lifecycle (`pty-process 0.5.4`):** Unix-only, 2 deps (`rustix` + opt `tokio`; replaces lagging `portable-pty 0.9.0` which pins `nix ^0.28`). Spawn every child in its own session (`setsid` + `TIOCSCTTY`), initialized with the actual pane `(cols, rows)` — never hardcoded `100x32` — and propagate `TIOCSWINSZ` (`SIGWINCH`) on every resize. Never hardcode `COLUMNS` (per `research-arch-pty.md` §4.2, `pacman` checks `COLUMNS` before `TIOCGWINSZ`).
2. **Single VT emulator with resize reflow:** Evaluate **`avt 0.21.0`** (1 dep, `no_std + alloc`, Apache-2.0, implements horizontal reflow + `DirtyRows`/`Transcript`/OSC 133) with a small ~30-line Ratatui cell widget — or **`alacritty_terminal 0.26.0`** (17 deps, full production VT fidelity + `FairMutex` + `MAX_LOCKED_READ = 65_535`). *Do not* assume `vt100 0.18.1` reflows (it truncates at `src/grid.rs:141-143`) and *do not* pair `vt100 0.18.1` with crates.io `tui-term 0.3.4` (which pins `vt100 ^0.16.2`).
3. **Raw chunk reads & bounded ring buffer:** Dedicated OS reader thread calls `read()` into a fixed buffer (no `bufio.Scanner`, no line-length cutoff), feeding raw bytes straight into the VT parser with a fixed-capacity scrollback ring buffer (e.g., 5,000–10,000 rows). Full audit transcripts stream directly to disk (`tracing`/log file), never into unbounded `Vec<String>`.
4. **`EIO`-aware EOF drain (`alacritty_terminal` pattern):** On Linux, master `read()` returns `EIO` when the slave closes; wait for child exit and run a final non-blocking drain loop until `EIO`/`Ok(0)`/`WouldBlock` (only using an idle grace timer if a detached grandchild holds the slave fd open with zero bytes arriving). Cancel sends `killpg(-pgid, SIGTERM)` with a grace period before `SIGKILL`.
5. **Honest structured progress strictly from real side-channels (`no-fake-data`):**
   - **APT/dpkg:** Parse `APT::Status-Fd=<N>` (`N > 0`: `pmstatus`, `dlstatus` = `0.8*bytes + 0.2*items`, `pmerror`, `pmconffile`; numeric fields use `std::locale::classic()`; note **`sudoers` `closefrom = 3`** trap in §7!). Key progress state by canonical package name with monotonic phase transitions (`Pending -> Downloading -> Unpacking -> Configuring -> Done`), enforcing `finished <= total`.
   - **pacman:** Upstream `pacman` CLI has **no** machine-readable progress mode and ignores `NO_COLOR` (pass `--color never` explicitly when monochrome/`NO_COLOR`). Show the **live VT pane** (rendering pacman's real bars cleanly without `--noprogressbar`) plus an **honest indeterminate spinner** — never regex-scrape `pacman` redraw frames or `PrettyProgressBar` PUA glyphs (`U+EE00..U+EE05`).
   - **dnf5 (future):** Keep PTY default; optional Phase 2 pure-Rust `zbus` adapter over `dnf5daemon-server` (`org.rpm.dnf.v0.*`) unlocks typed download + transaction signals with Polkit isolation and zero C++ FFI.
   - **Sub-cell bars vs spinners:** Use `▏▎▍▌▋▊▉█` strictly when real numeric numerator/denominator exist, `▁▂▃▄▅▆▇█` sparkline strictly from real sampled bytes/sec, and visually distinct spinner (`⠋⠙…` / `|/-\` / `[busy]`) when indeterminate.
6. **Build parsers strictly from recorded real PTY captures** (`terminal-fixture-recorder` skill).

#### 5. Required Regression Tests
- `RT-01` (`F-04`, M1), `RT-02` (`F-16`, M1), `RT-03` (`F-08`, M1), `RT-04` (`F-09`, M1), `RT-05` (`F-13`, M1), `RT-06` (`F-14`, M1), `RT-07` (`F-02`, M3), `RT-08` (`F-06` + `no-fake-data`, M1/M3), `RT-09` (`F-06` `no-fake-data` stalled child, M1), `RT-10` (pacman `NO_COLOR` -> `--color never` + no `COLUMNS`, M2), `RT-11` (`sudoers` `closefrom=3` status-fd harness, M3). Detailed specifications in §6.

---

### RC-2: Push-Per-Event Loop, Always-On Tick Timer, & Unbounded UI-Thread Work
**Grouped findings:** `F-05` (H-03, High, **CONFIRMED**), `F-07` (H-04, High, **CONFIRMED**), `F-11` (New, High, **CONFIRMED** — *idle CPU half; RSS half is RC-5*), `F-17` (New, Medium, **CONFIRMED**), `F-18` (New, Medium, **CONFIRMED**), plus `F-23` item (`30ms` sleep inside PTY reader at `runner.go:658`).

#### 1. Structural Root Cause
`rig` v1 couples background producers directly to Bubble Tea's single-event-per-frame `Update()`/`View()` cycle:
- The PTY reader pushes every parsed event via a **blocking send** (`ch <- msg`, buf 256) and sleeps `30ms` inside the reader loop on confirm prompts.
- Every delivered message unconditionally increments `m.uiGen++`, invalidating `bodyRenderKey` and forcing a full `View()` redraw — so backpressure flows straight backwards into the package manager child.
- At idle, `netstatus.Machine` fires a `66ms` animation timer enabled **by default**; although `bodyRenderKey` caches the body string, `view.go` still rebuilds the header, calls `lipgloss.Blend1D(101, ...)`, re-joins the entire frame, and runs Bubble Tea's full 120×34 cell diff ~14×/sec.
- Heavy work (index construction, full-catalog repo counting, chrome rendering just to measure `bodyHeight`, unpooled fuzzy slabs, full `cvt` renders on `j`/`k`) runs synchronously on the UI thread, and `runRemoveSearchCmd` shares mutable `*Model` directly with a background goroutine.

#### 2. Evidence (Code Read vs Runtime)
- **Code read — blocking send & dead-channel stall (`F-05`):** `internal/app/update_tx.go:511` (`ch := make(chan tea.Msg, 256)`), `529` (`ch <- txProgressMsg{ev: ev}`), `internal/app/update.go:316-321` (`waitProgressCmd` only re-armed if `m.modal == ModalProgress`). If the user leaves `ModalProgress`, the 256-slot channel fills, blocking the reader, kernel PTY buffer, child package manager, and `<-readDone` (`runner.go:698`).
- **Code read — full `Update`+`View` per event (`F-07`):** `update_tx.go:759-767` reads 1 msg; `update.go:134` runs `m.uiGen++` before `txProgressMsg` (only `netAnimTickMsg`, `netProbeScheduleMsg`, `netProbeDoneMsg` bypass it at `104-132`).
- **Runtime measured + Code read — idle CPU burn (`F-11`):** Measured on CachyOS (120×34 PTY, warm cache, after 12 s warmup):
  - **Default (truecolor, HUD anim ON):** window 1 **9.20% CPU** (14.2 PTY reads/s, 1,849 B), window 2 **11.29% CPU** (13.7 reads/s, 1,785 B).
  - **`NO_COLOR=1` (HUD anim OFF):** window 1 **0.00% CPU** (0.0 reads/s, 0 B), window 2 **0.00% CPU** (0.0 reads/s, 0 B).
  - Code causes: `internal/config/config.go:147-155` (`Enabled: true, Animation: true`), `internal/netstatus/machine.go:24` (66 ms tick), `internal/ui/components/netstatus.go:244` (`Blend1D(101, ...)`), `internal/app/view.go:95-128`. *(Note: exact per-function CPU share is **not measured** — `pprof` was not run.)*
- **Code read — data race (`F-17`):** `internal/app/update_sync.go:406-437` captures `m` and reads `m.instIdx`, `m.installed`, `m.removeFilter` on a goroutine while `applySnapshot` mutates them on the UI thread (contrast `runInstallSearchCmd` at `398-402` which snapshots first). `go test -race` passed only because existing tests did not interleave sync completion with Remove typing.
- **Code read — UI-thread hitches (`F-18`):** `update_sync.go:303-318` runs `search.NewIndex` twice + two searches inside `Update()`; `layout_variants.go:295-301` loops all of `m.available` inside `View()` per zero-count repo; `model.go:841-845` calls `renderChromeTop` inside `bodyHeight` just to count `\n`; `search/matcher.go:123` allocates a fresh 16 KiB slab per shard per search; `update_tx.go:663-670` calls `Viewport(0)` inside `j`/`k` key handler.
- **Code read — sleep in PTY reader (`F-23`):** `runner.go:658` sleeps `30ms` inline in the reader goroutine on confirm prompts.

#### 3. User-Visible Manifestation
- Bursty transaction output stalls the package manager itself (or risks deadlock if the modal closes) and spikes CPU re-rendering hundreds of frames/sec.
- Leaving `rig` open and idle burns **9%–11% CPU** continuously, draining laptop battery and spinning fans.
- Sync completion, Workbench redraws, and rapid typing hitch noticeably; typing in Remove during sync risks a data race / panic / stale orphan results.

#### 4. Eliminating `rig` v2 Design Change
1. **Non-blocking latest-state snapshot channel (never push-per-line):** PTY reader drains at full OS speed into the VT grid and updates a `tokio::sync::watch` / `Arc<Mutex<TermState>>` (with fair locking & `MAX_LOCKED_READ = 65_535`, per `research-arch-pty.md` §3.3) plus a coalesced dirty wake signal (`AtomicBool` + `Notify`). Reader **never** waits on the UI thread and **never** calls `sleep()`.
2. **Dirty-flag, event-coalescing, 60 fps-capped event loop (`research-perf-ux.md` §1.1):** Drain all ready terminal/background events before rendering at most 1 frame per `16.67 ms`. Zero always-on animation timers by default (drop the animated network HUD entirely, or gate any optional spinner/`tachyonfx` effect strictly on active work AND `!reduced_motion`). Skip `terminal.draw()` entirely when `!state_dirty`. Filter `key.kind == KeyEventKind::Press`. Wrap `terminal.draw()` in `crossterm::{Begin,End}SynchronizedUpdate` (`DEC ?2026`) with guaranteed `ESU` cleanup on panic/exit.
3. **Pure TEA + Rust ownership (`Send` + immutable snapshots):** Background search runs inside **`nucleo`** (`Injector` + `tick(10)` + immutable `Snapshot<T>`, wrapped behind an internal `SearchEngine` trait), eliminating both `F-17` (compile-time impossibility of racing mutable UI state) and `F-18` (zero UI-thread index builds, zero unpooled slabs). Precompute per-repo counts once per sync; compute `bodyHeight` via pure integer arithmetic (`Rect` math), never widget rendering; render only visible viewport rows (`snapshot.matched_items(off..off+h)`).

#### 5. Required Regression Tests
- `RT-12` (`F-05`, M1), `RT-13` (`F-07`, M1/M4), `RT-14` (`F-11` CPU, M4), `RT-15` (`F-17`, M4), `RT-16` (`F-18`, M4). See §6.

---

### RC-3: Environment-Based Credential Passing & Missing Privilege Isolation
**Grouped findings:** `F-01` (New, **Critical**, **CONFIRMED**), plus `F-23` askpass items (`createAskpassHelper` dead code at `runner.go:204-218`, duplicated `createAskpassScript` at `backend/helpers.go:297-310`).

#### 1. Structural Root Cause
Instead of passing a sudo password strictly to the elevating boundary over a private kernel descriptor or letting the escalator prompt directly inside the PTY, `rig` v1 writes a shell script printing `$RIG_SUDO_PASS` and appends `"RIG_SUDO_PASS="+sudoPass` to `cmd.Env`. Because AUR helpers (`yay`/`paru`) also set `NeedsSudoAuth: !p.isRoot()`, `rig` hands the user's plaintext sudo password inside the process environment to unprivileged third-party helpers that execute arbitrary `PKGBUILD` shell functions (`prepare()`, `build()`, `check()`, `package()`). Additionally, `sudoPass` sits in an unzeroed Go `string` on `Model` for the entire session, and `doas` has no `-A`/`-S` support (`research-arch-pty.md` §4.6).

#### 2. Evidence (Code Read)
- `internal/runner/runner.go:244`: `askBody := "#!/bin/sh\nexec printf '%s\\n' \"$RIG_SUDO_PASS\"\n"`
- `internal/runner/runner.go:402-404`:
  ```go
  if askpassPath != "" && sudoPass != "" && !useDoas {
      cmd.Env = append(cmd.Env, "SUDO_ASKPASS="+askpassPath, "RIG_SUDO_PASS="+sudoPass)
  }
  ```
- `internal/backend/aur/provider.go:845-852,873-880`: `yay`/`paru` specs set `NeedsRoot: false, NeedsSudoAuth: !p.isRoot()`.
- `internal/backend/helpers.go:261,304`: duplicates the exact same `RIG_SUDO_PASS` env leak + `createAskpassScript`.
- `internal/app/model.go:154`: `sudoPass string` retained in memory without zeroing.
- `internal/runner/runner.go:204-218`: `createAskpassHelper` is dead code (called only from `runner_test.go:20`).

#### 3. User-Visible Manifestation
Any malicious, compromised, or overly verbose `PKGBUILD` / build hook / child tool spawned by `yay` or `paru` can read `RIG_SUDO_PASS` straight from its environment or `/proc/<pid>/environ` — full local privilege compromise on a routine AUR install. Any crash dump or debug env log leaks the user's password.

#### 4. Eliminating `rig` v2 Design Change
**Zero-secret child environment invariant:**
1. **Never put credentials in environment variables or CLI arguments** — forbidden across the entire workspace (checked via `cargo-deny`/CI grep + runtime test).
2. **Preferred elevation flow:** Probe `sudo -n true` (or `doas -n true`) first. When authentication is required, let `sudo` / `doas` prompt interactively **inside the single unified PTY** (which also handles `doas`, since `doas(1)` lacks `-A`/`-S` per `research-arch-pty.md` §4.6). Keep no plaintext password on `AppState` at all during normal interactive execution.
3. **If askpass (`sudo -A`) is used for non-interactive sudo:** Store any password strictly in `secrecy::SecretString` (`zeroize`-backed), clear immediately after elevation succeeds, and deliver it **only** to a tiny compiled askpass helper binary/script inside a `0700` temp directory (created with `O_NOFOLLOW`, deleted on drop) over a **private `0600` Unix domain socket** authenticated by peer UID (`SO_PEERCRED`), **never** via env var. Never pass `SUDO_ASKPASS` or any askpass socket env to unprivileged AUR helpers (`yay`/`paru`/`makepkg`) — split AUR builds so only the final `pacman -U` step (or `PACMAN_AUTH` pointing to a socket-free interactive auth or narrowly scoped wrapper) requests root, and **never** expose credentials to `PKGBUILD` shell functions.
4. **Centralize one elevation helper module** in `rig-exec` (eliminating `runner.go` vs `helpers.go` duplication and dead code). Note `sudoers` `env_reset`: pass `LC_ALL=C` / `DEBIAN_FRONTEND=noninteractive` via `sudo env VAR=val <cmd>`, not just `Command::env(...)`.

#### 5. Required Regression Tests
- `RT-17` (`F-01` env isolation, M1/M2 — **Security blocker**), `RT-18` (`F-01` AUR `PKGBUILD` isolation, M2), `RT-19` (`F-01` `doas` interactive fallback + `sudoers` `env_reset` wrapper, M1/M2). See §6.

---

### RC-4: Uncached, Unscoped Subprocess Storms & Blocking Startup/Completion Paths
**Grouped findings:** `F-10` (H-10, High, **CONFIRMED**), `F-12` (New, High, **CONFIRMED**), `F-15` (New, High, **CONFIRMED**), plus `F-23` items (`aur/provider.go:573` `vercmp` loop, `arch/provider.go:634` `context.Background()`).

#### 1. Structural Root Cause
`rig` v1 has no shared per-sync snapshot/query coordinator and no strict separation between **fast cache-backed read paths** (TUI first frame, shell completion) and **slow live backend refreshes**. `MultiProvider` calls `ListRepos`, `ListAvailable`, `ListInstalled`, and `ListUpdates` independently without sharing `pacman -Q`/`-Sl`/`pacman-conf` results, ignores `--pacman` source scoping on CLI paths, calls `repoMgr.ListRepos(context.Background())` synchronously before even starting the TUI, and drops `context.Context` deadlines inside `aur.HasPackage`.

#### 2. Evidence (Runtime Measured + Code Read)
- **Runtime measured (CachyOS, isolated XDG dirs, `PATH` shim counting):**
  - `rig search --pacman ripgrep` (cold): **5,060.3 ms** (shim: 3,860.3 ms, **26 subprocesses**: `pacman-conf --repo-list` ×4, `pacman -Sl` ×3, `pacman -Q/-Qeq/-Qdq` ×2 each, `flatpak` ×3 despite `--pacman`, `checkupdates` ×3).
  - `rig list --installed --pacman`: **5,690.4 ms** (shim: 5,808.2 ms, **18 subprocesses**, incl. `flatpak list` and `yay -Sl aur --color never` despite `--pacman`).
  - `rig __complete remove ''`: **4,673.0 ms** (shim: 4,833.7 ms, **13 subprocesses**, incl. `flatpak list`, 10× `arch.ListInstalled`, `yay -Sl aur --color never`).
  - `rig __complete install --pacman rip`: **523.1 ms**.
  - `rig repos list`: **1,255.1 ms** (**5 subprocesses**: `pacman-conf --repo-list`, `pacman -Sl`, `flatpak remotes`, `flatpak remote-ls` ×2).
  - TUI `first_byte` (warm cache, 120×34 PTY): **1,218.7 ms** (default) and **1,077.7 ms** (`NO_COLOR=1`) — nearly 100% caused by `ListRepos` before `tea.NewProgram(m).Run()`.
- **Code read:**
  - `internal/backend/arch/provider.go:223-307`: `ListInstalled` executes 10 sequential subprocesses; `pacman -Sl` duplicated at lines `150`, `312`, `819`.
  - `internal/backend/aur/provider.go:478-483`: runs `pacman -Qm/-Qeq/-Qdq` again during `SyncAllFast`. `apt`, `dnf`, and `apk` lack `CatalogFastProvider`.
  - `internal/backend/aur/provider.go:166`: `HasPackage` calls `p.ensureIndexLoaded(context.Background(), true)`, discarding `completeFastTimeout` (`1800ms`).
  - `internal/cli/complete.go:477-492`: hits live `env.Provider.ListInstalled(fastCtx)` **before** `env.CacheStore.Load()`.
  - `cmd/rig/main.go:163-166`: synchronous `repoMgr.ListRepos(context.Background())` before launching TUI.
  - `internal/backend/aur/provider.go:573` (spawns `vercmp` per foreign package); `internal/backend/arch/provider.go:634` (`context.Background()`).

#### 3. User-Visible Manifestation
- Every TUI launch stares at a blank terminal for **1.1–1.2 seconds** even with a warm cache.
- Pressing `Tab` after `rig remove ` freezes the user's shell for **~4.7–4.8 seconds**.
- Cold CLI commands with `--pacman` waste **3.9–5.8 seconds** invoking `flatpak`, `yay`, `checkupdates`, and duplicate `pacman -Sl` calls the user didn't ask for.

#### 4. Eliminating `rig` v2 Design Change
1. **Cache-first TUI startup (<50 ms first frame):** Enter alternate screen and draw immediately from the validated `rkyv` cache (or empty loading shell on first run). Move repo discovery, validation, and live sync strictly to background `tokio` tasks returning **generation-tagged** messages (`sync_gen`) so stale snapshots never overwrite newer mutations.
2. **Cache-first shell completions (<50 ms):** Completions read **only** local cache / fast local snapshot — zero live helper calls (`yay`/`paru`), zero remote calls, and strict `CancellationToken`/`tokio::time::timeout` propagation through every backend trait method (no `context.Background()` equivalent anywhere in `rig-backends`).
3. **Per-sync `QueryContext` snapshot + strict source scoping:** Fetch `pacman -Q`/`-Qeq`/`-Qdq`/`-Qmq`/`-Qdtq`, `pacman-conf --repo-list`, `pacman -Sl`, and `expac` **at most once** per sync (preferring single `expac` invocations where installed, and sharing the snapshot across `arch` + `aur`). Filter backend dispatch strictly to the requested `--source`/`--pacman` flags before calling any provider.
4. **Generation-tagged async effects (`yazi` pattern):** Every spawned background task carries a monotonic `gen: u64`; `update()` drops any completion whose `gen` does not match the current active generation (eliminating stale-overwrite races).

#### 5. Required Regression Tests
- `RT-20` (`F-10` subprocess budget & source scoping, M2), `RT-21` (`F-12` cache-first completion + deadline cancellation, M6), `RT-22` (`F-15` async first-frame latency, M4), `RT-23` (generation-tag stale-result drop, M4). See §6.

---

### RC-5: Multi-Copy In-Memory Catalog Representation
**Grouped findings:** `F-11` (New, High, **CONFIRMED** — *1.70–1.76 GiB RSS half; idle CPU half is RC-2*).

#### 1. Structural Root Cause
`rig` v1 persists `catalog-cachyos.gob` (**34 MiB**) and `aur-meta.json.gz` (**14.8 MiB** compressed, **130,647 entries**) — **48.8 MiB on disk** — yet balloons to **1,697–1,756 MiB RSS** (**35×–50× amplification**). Static inspection shows catalog strings and structs are replicated across five live, uncompressed, GC-scanned Go heap structures (`m.available`, `m.byPkgName`, `m.availIdx` with `util.Chars` + `nameLower` + `descLower`, `aur.metaByName`, and `aur.aurNames`), compounded by eager full AUR metadata loading at startup. *(Honesty note: exact RSS bytes per structure are **unverified** — `pprof` heap profile was not run.)*

#### 2. Evidence (Runtime Measured + Code Read)
- **Runtime measured (CachyOS, warm cache, settled after sync):**
  - Default mode: **VmRSS 1,697.0–1,697.2 MiB / VmHWM 1,697.2 MiB**.
  - `NO_COLOR=1` mode: **VmRSS 1,756.3 MiB / VmHWM 1,756.3 MiB** (proves high RSS is independent of HUD animation).
  - Disk cache: `catalog-cachyos.gob` = 34 MiB, `aur-meta.json.gz` = 14.8 MiB (130,647 entries), `aur-meta.etag` = 17 B.
- **Code read:** Five overlapping in-memory indexes/maps listed in `AUDIT.md` (`F-11`), plus `gob` decode heap churn.

#### 3. User-Visible Manifestation
A terminal package manager consumes **~1.7 GiB of RAM** just sitting idle on a warm cache — unacceptable on laptops, VMs, containers, or tiling-WM workstations.

#### 4. Eliminating `rig` v2 Design Change
1. **Zero-copy / compact validated cache (`rkyv >= 0.8.18` + `memmap2 >= 0.9.12`):** Replace `bincode` (officially **unmaintained**, `RUSTSEC-2025-0141`, literal `compile_error!`) with `rkyv` (all 5 2026 advisories patched by `0.8.18`) behind a **magic + schema version + alignment header**, always validated with `rkyv::access` (`bytecheck` enabled — never `access_unchecked`), written atomically via temp file + **`rename(2)`** (preventing `SIGBUS`/UB on `Mmap::map`). Pin `rkyv` format flags. Measure `std::fs::read` into `AlignedVec` vs `Mmap::map` (and `postcard` for small state blobs) before locking in `unsafe` mmap.
2. **Single-owner compact catalog + lazy AUR metadata:** Keep **one** canonical `Catalog` (no 5× struct duplication); reference packages inside UI lists and search results by compact `u32` index/`PkgId` instead of cloning `Package` structs. Defer full 130k-entry AUR description/metadata loading to lazy/on-demand or mmap'd archive lookup (target RSS **<100 MiB** on full Arch+AUR warm cache; measure in `M4`/`M5`).
3. **Note on `nucleo`:** `nucleo` presegments haystacks into `Utf32String` (with ASCII byte fast path), so avoid feeding huge unused fields (e.g., full URLs/depends/AUR descriptions when searching names) into the `Injector`.

#### 5. Required Regression Tests
- `RT-24` (`F-11` RSS budget benchmark on real Arch catalog, M4/M5), `RT-25` (`rkyv` corrupt/version-mismatch cache fallback + atomic rename test, M0/M4). See §6.

---

### RC-6: Stringly-Typed Contracts, Cross-Layer Coupling, & Synthetic Test Masking
**Grouped findings:** `F-03` (New, **Critical**, **CONFIRMED**), plus `F-23` items (3× `reconcileInstalledStatus`, `backend/arch` import leak into 6 UI + 2 CLI files, ignored `config.Save` errors, `os.Remove(lockPath)` flock race, 150 ms `os.Exit`, stale `db.lck` fallback, zero unit tests in `appmeta`/`theme`/`views`).

#### 1. Structural Root Cause
Core domain contracts are passed between packages as **untyped strings** (`AppliedPackages []string`) rather than shared algebraic types, allowing producers and consumers to silently drift apart. That bug survived CI **solely because a unit test (`app_test.go:1530`) invented a synthetic fixture (`"-beta"`) matching the consumer's wrong assumption rather than testing the real producer's output**. The same loose boundaries allowed 6 UI files and 2 CLI files to import `backend/arch` for byte formatting, `reconcileInstalledStatus` to be copy-pasted in 3 packages, `config.Save` errors to be discarded, `flock` lockfiles to be unlinked (inode race), and `appmeta`/`theme`/`views` to ship with zero tests.

#### 2. Evidence (Code Read)
- **Producers (`F-03`):**
  - `internal/runner/runner.go:639`: `entry := ev.PkgAction + ":" + ev.PkgName`
  - `internal/runner/interactive.go:660`: `entry := ev.PkgAction + ":" + ev.PkgName`
  - `internal/app/update.go:493`: passes `m.ptyTargets` (`"install:<target>"`/`"remove:<target>"`, `model.go:966`)
  - `internal/ui/modals/summary.go:142`: splits on `":"`
- **Consumer (`F-03`):** `internal/app/update_tx.go:838-861`: switches on `strings.HasPrefix(item, "-")`, `"+"`, `"~"` — matches **none** of the real producer outputs.
- **Masking test (`F-03`):** `internal/app/app_test.go:1530`: `AppliedPackages: []string{"-beta"}` (hand-invented synthetic string!).
- **Other `F-23` sites:** `cmd/rig/main.go:396` (`os.Remove(lockPath)`), `cmd/rig/main.go:245` (`time.Sleep(150ms); os.Exit`), `internal/backend/lock.go:41` (stale `db.lck` blaming unrelated processes), `internal/app/update_keys.go:117,502,514` & `update_tx.go:397` (ignored `config.Save` errors), `reconcileInstalledStatus` ×3 (`arch/provider.go:187`, `app/update_sync.go:214`, `cli/catalog.go:159`), 0 test files in `internal/appmeta`, `internal/ui/theme`, `internal/ui/views`.

#### 3. User-Visible Manifestation
- After any transaction succeeds, cascaded/dependency installs, upgrades, and removals are **silently ignored** in the immediate UI state update; the Remove/Install lists show stale status until a slow background re-sync finishes.
- Racing `rig` instances can lock distinct inodes when `flock` unlinks `lockPath`.
- Signal exit can abruptly `os.Exit` after 150 ms without waiting for child cleanup; `config.Save` failures vanish silently; stale `db.lck` blames unrelated processes like `checkupdates` or `dnf`.

#### 4. Eliminating `rig` v2 Design Change
1. **Shared typed domain crate (`rig-core`):** Define `AppliedChange { op: TxOp, key: PkgKey }` (where `TxOp` is an exhaustive Rust enum `Install | Upgrade | Downgrade | Reinstall | Remove | Purge`), `ByteSize`, `parse_bytes` (single canonical SI vs IEC helper), `reconcile_installed`, and `format_bytes`. Enforce strict workspace dependency graph: `rig-tui` never imports `rig-backends::arch`; `rig-core` has zero I/O.
2. **End-to-end producer-to-consumer contract tests (zero synthetic format invention):** Follow `no-fake-data`: tests feed actual producer values (or recorded PTY outputs) directly into consumers — never hand-coded alternate wire formats.
3. **Explicit error handling & safe POSIX locking:** Never unlink `flock` lockfiles on release; check APT/dpkg locks via read-only `fcntl(F_GETLK)` (NOT file existence — `/var/lib/dpkg/lock*` remain on disk when unlocked per `research-arch-pty.md` §4.6!); treat `pacman`'s `db.lck` as potentially stale without auto-deleting or blaming unrelated commands. Propagate config save errors to the status/error banner via `thiserror`.
4. **Release-mode terminal safety (`panic = "abort"`):** Because `panic = "abort"` skips `Drop` guards (`research-crates.md` §6), restore raw mode / alt screen / mouse / `EndSynchronizedUpdate` inside a chained `std::panic::set_hook` **before** `color-eyre` prints.

#### 5. Required Regression Tests
- `RT-26` (`F-03` end-to-end `AppliedChange` test, M1/M4), `RT-27` (`F-23` `flock` inode race + APT `F_GETLK` lock test + `panic` hook terminal restoration, M0/M3), `RT-28` (`F-23` unified `parse_bytes` property test, M0). See §6.

---

### RC-7: Policy-Driven Visual Constraints & Ad-Hoc Per-View Rendering
**Grouped findings:** `F-19` (H-11, Medium, **REFINED**), `F-22` (New, Medium, **CONFIRMED**).

#### 1. Structural Root Cause
`AGENTS.md:85` enforced a blanket *"never hardcode custom hex palettes"* rule, locking all views and modals to raw ANSI 0–15 indices whose contrast and luminance hierarchy depend wildly on the user's terminal theme — while ironically leaking an `OSC 4` truecolor dot blend into the header HUD. Simultaneously, each view independently computed column widths from visible rows only, hardcoded `repoW = 10`, ignored pane bounds in `repos.go`, dropped `search.Match.Positions`, and duplicated keybindings into a hardcoded help table.

#### 2. Evidence (Code Read)
- `AGENTS.md:85`, `internal/ui/theme/theme.go:168-188` (exclusively ANSI 0–15 names + `NoColor{}`).
- Exception: `internal/app/netstatus.go:191-195` (`OSC 4` query) + `internal/ui/components/netstatus.go:144-147,237-249` (truecolor blend for HUD dot).
- `internal/search/matcher.go:138-148`: computes `Match.Positions`, never rendered.
- `internal/ui/views/install.go:110-114`, `remove.go:94-98`, `updates.go:75-79`, `repos.go:50-55`: `nameW` computed from visible window only (horizontal jitter on scroll).
- `internal/ui/views/install.go:140`: fixed `repoW = 10` truncates `[cachyos-v3]`, `[extra-testing]`.
- `internal/ui/views/repos.go:101-120`: ignores width/height.
- `internal/ui/modals/overlays.go:428-449`: hardcoded `helpShortcutPairs` drifts from `update_keys.go:264,441` (omits `Ctrl+Space` and `b` Omarchy bypass).

#### 3. User-Visible Manifestation
Flat visual hierarchy, unpredictable muted-text contrast across user terminals, visual mismatch between truecolor HUD dot and ANSI-16 body, columns jumping horizontally on every scroll step, clipped repo badges, missing fuzzy-match highlights, and incomplete shortcut help.

#### 4. Eliminating `rig` v2 Design Change
1. **WCAG-verified semantic theme system (`research-perf-ux.md` §3):** Ship **Tokyo Night (Night)** (`bg #1a1b26`) as default alongside Catppuccin Mocha, Gruvbox Dark (medium), Nord, Rosé Pine (main), (optional Kanagawa Wave — confirm in `DESIGN.md`), plus an explicit `terminal` (ANSI-16 inheritance) theme and full `NO_COLOR`/`CLICOLOR`/`CLICOLOR_FORCE` precedence (`Modifier::REVERSED` selection). Apply the verified §3.3 AA 4.5:1 & CVD fixes (e.g., Tokyo Night `text_muted = #7b81a7` instead of `2.76:1` `comment #565f89`, `selection_bg = #292e42` instead of `blue0 #3d59a1`, `success = green1 #73daca` to avoid `ΔE₀₀ = 0.9` deuteranopia collapse). Hand-pin `xterm-256` fallback indices (neither naive sRGB nor ΔE₀₀ avoids all surface collisions). Always pair status color with icon + label (SC 1.4.1); auto-detect only `ascii` vs `unicode`, keeping `nerd` opt-in.
2. **One responsive layout + stable column width budgets + single-source keymap:** Breakpoints `>=120` (split), `80..119` (drawer/overlay), `<80` (single column). Compute column budgets from catalog/pane widths (not visible slice), size `repo` badge column dynamically up to a readable cap, wrap detail panes to `area.width`, render `nucleo` match indices, and generate input dispatch + footer hints + `?` help modal from **one** `KeyBinding` registry (`lazygit` pattern).

#### 5. Required Regression Tests
- `RT-29` (`F-19` WCAG 2.1 AA contrast & CVD automated test across all palettes + `NO_COLOR`, M4/M5), `RT-30` (`F-22` `TestBackend` + `insta` snapshot tests: scroll width stability, fuzzy highlights, repo badges, 3 breakpoints, single-source help completeness, M4/M5). See §6.

---

### RC-8: Horizontal Scope Expansion Ahead of Core Contracts & Container Verification
**Grouped findings:** `F-20` (H-12, Medium, **CONFIRMED**), `F-21` (New, Medium, **CONFIRMED**).

#### 1. Structural Root Cause
`rig` v1 expanded horizontally to **41,923 Go LOC** across 8 package-manager backends, 4 layouts, 4 shell completions, and an animated network telemetry HUD before solidifying core execution, progress, credential isolation, shared helpers, and container-verified backend tests. Unexercised backends drifted quietly from both docs and reality.

#### 2. Evidence (Measured + Code Read)
- **Measured (`F-20`):** 111 `.go` files, **41,923 LOC** (31,655 src + 10,268 test; 32.44% ratio), top 10 files 924–1,892 LOC, churn concentrated in `update.go` (6,318 lines / 12 commits), `cli/run.go` (2,302 / 6), `registry.go` (1,599 / 5).
- **Code read (`F-21`):**
  - `apt/provider.go:581`, `dnf/provider.go:576`, `zypper/provider.go:502`, `apk/provider.go:388`, `flatpak/provider.go:477`: hardcode `Validated: true` in `PreviewReorder` with zero validation run.
  - `apk/provider.go:346-353`: `ProtectedPackages` omits running kernel (contradicts `docs/backends.md:54`).
  - `zypper/provider.go:521-527`: `ListBackups` returns `nil, nil` and `RollbackBackup` errors (contradicts `docs/backends.md:16`).
  - `dnf/provider.go:240-276`, `zypper/provider.go:243-278`: `DryRun` runs per-package `Inspect` instead of native solver dry-run.
  - 4 inconsistent byte-unit parsers (`1024^n` in `runner/progress.go:328-336`, `arch/parsers.go:397-406`, `search/query.go:726-742` vs `1000^n` in `backend/helpers.go:115-130`).
  - `internal/backend/apt/parsers.go:69-79`: `seen[name]` tracks only last index, allowing duplicate non-adjacent repos.

#### 3. User-Visible Manifestation
Users see false "Configuration validated" badges on unvalidated config edits, lose kernel-removal protection on Alpine, hit broken rollback stubs on openSUSE, get misleading DNF/Zypper dry-run previews, and encounter inconsistent package sizes between search filters and displays.

#### 4. Eliminating `rig` v2 Design Change
1. **Tight, phased v2 scope:** Ship rock-solid core execution (`rig-exec`) + **Arch/pacman + AUR** (`M2`), then **APT** (`M3`), then **DNF5** (`M3`/`M5+` with optional `dnf5daemon-server` D-Bus). Defer `zypper`, `apk`, `flatpak`, `snap`, 4 extra layouts, and animated HUD chrome until primary backends pass recorded fixture and container verification (`distro-podman-tests`).
2. **Capability-honest trait contracts:** `PreviewReorder` returns `ValidationStatus::Verified | Unverified` (never hardcoded `true` without running a validator!). Unimplemented optional capabilities are omitted from trait impls or return `Unsupported`, matching docs generated/tested from actual capabilities.
3. **One canonical `parse_bytes` in `rig-core`** (explicit IEC `KiB`/`MiB` vs SI `KB`/`MB` distinction) and `HashSet`-based repo dedup.

#### 5. Required Regression Tests
- `RT-31` (`F-21` capability honesty, `Validated: Unverified` default, APT non-adjacent repo dedup, M3/M5), `RT-32` (`no-fake-data` release binary & CI gate — no demo strings, `cargo-deny` advisory/license gate, M0/M6). See §6.

---

## 6. Complete Regression Test Specification (`RT-01` – `RT-32`, Mapped to `M0`–`M6`)

Every confirmed and refined finding (`F-01`–`F-23`) maps to at least one concrete v2 test below. Tests marked **[Container/Fixture Required]** cannot run live on this host until `podman` (or recorded cross-distro fixtures) is available.

| Test ID | Covers | Milestone | Type | Concrete Test Case & Invariant / Assertion |
| --- | --- | --- | --- | --- |
| `RT-01` | `F-04` (H-01) | `M1` | Replay / unit | Replay raw PTY bytes containing `\r` progress-bar redraws and CSI cursor-up/down (from recorded `pacman` capture). **Assert:** VT grid updates in place on the same row(s); scrollback row count does **not** grow per `\r` frame; zero regex line-split parser exists in `rig-exec`. |
| `RT-02` | `F-16` | `M1` | PTY integration | Spawn test child emitting a 512 KiB single-line payload (no `\r`/`\n`) followed by `\nFINAL_ERR_MARKER\n`. **Assert:** reader completes with zero silent abort; `FINAL_ERR_MARKER` appears intact in VT screen/scrollback and transcript. |
| `RT-03` | `F-08` (H-06) | `M1` | Stress / unit | Feed 50,000 lines of mixed `\r` redraws + real log lines into `rig-exec` with scrollback cap = `5_000`. **Assert:** in-memory scrollback row count `<= 5_000` and heap size stays bounded; real error lines aren't evicted by duplicate `\r` frames. |
| `RT-04` | `F-09` (H-07) | `M1` | PTY integration | Spawn child that writes trailing marker `TAIL_OK`, exits immediately while a pipe/subshell delays flush by 400 ms (beyond v1's 200 ms / 350 ms timers). **Assert:** `EIO`/EOF drain captures `TAIL_OK` intact; separate test with detached grandchild holding slave fd open without writing terminates cleanly after idle grace timeout without hanging. |
| `RT-05` | `F-13` (H-08) | `M1` | Architecture / integration | Run both non-interactive (`--noconfirm`) and interactive commands through the single `rig-exec` PTY engine. **Assert:** both share identical resize, ring buffer, drain, and cancellation codepaths (no duplicate runner / `tea.ExecProcess` / `doas_linux` fork). |
| `RT-06` | `F-14` (H-09) | `M1` | PTY integration | Spawn child printing `stty size` at initial `80x24`, resize pane to `132x40`, trigger `SIGWINCH`, print `stty size` again. **Assert:** child observes `(24, 80)` then `(40, 132)`; VT grid dimensions match pane and reflow wrapped text (if `avt`/`alacritty_terminal`). |
| `RT-07` | `F-02` (H-05) | `M3` | Fixture replay + `proptest` | Replay real `APT::Status-Fd` capture covering `dlstatus`, `pmstatus` (`unpacking` + `configuring` for 6 packages), `pmerror`, `pmconffile`, plus multi-step sequence **[Fixture Required]**. **Assert:** per-package state machine transitions monotonically; `finished <= total` (never `12/6`); `proptest` asserts arbitrary interleaved status events never regress `finished` or exceed `total`. |
| `RT-08` | `F-06` (H-02) | `M1`/`M3` | `no-fake-data` unit | Pass zero input bytes to progress controller and advance tokio paused clock by 60 s. **Assert:** percentage, bytes, speed, ETA, and completed count are completely unchanged (`None` / indeterminate); when `APT::Status-Fd` supplies real `dlstatus`, sub-cell bar (`▏..█`) matches observed fraction. |
| `RT-09` | `F-06` (H-02) | `M1` | `no-fake-data` PTY | Spawn child that prints 1 header line then sleeps indefinitely (stalled download). **Assert:** UI shows indeterminate spinner (visually distinct from bar) + real elapsed time; zero advancing percentage bar, zero invented ETA/speed. |
| `RT-10` | `F-06` / R3 | `M2` | Unit | Build `pacman` `CommandSpec` under `NO_COLOR=1` and under default color mode at `120x34`. **Assert:** `--color never` passed when `NO_COLOR=1`; `COLUMNS` is **never** hardcoded in env; `--noprogressbar` is **not** forced on PTY-backed runs. |
| `RT-11` | `F-02` / R3 | `M3` | Integration **[Container Required]** | Run APT status-fd execution via `sudo` with default `sudoers` (`closefrom = 3`, `env_reset`). **Assert:** status updates actually arrive (via wrapper/FIFO, not silently closed fd 3) and `DEBIAN_FRONTEND=noninteractive` / `LC_ALL=C` reach `apt-get`. |
| `RT-12` | `F-05` (H-03) | `M1` | Stress PTY | Flood 10 MiB of output from child while UI thread is deliberately paused for 2 s (and while progress modal is hidden). **Assert:** child finishes writing without blocking on UI; reader never drops/deadlocks; on resume UI displays latest coherent VT snapshot. |
| `RT-13` | `F-07` (H-04) | `M1`/`M4` | Unit / perf | Pump 1,000 PTY chunks over 100 ms into event loop with paused/mocked clock. **Assert:** `terminal.draw()` executes at most `ceil(100 / 16.67) + 1 <= 7` times (60 fps cap) with a trailing flush showing final state; `DEC ?2026h/?2026l` balanced on every draw. |
| `RT-14` | `F-11` (CPU) | `M4` | PTY runtime bench | Launch compiled `rig` v2 in 120×34 PTY, wait for sync settle, measure two 5 s windows via `/proc/<pid>/stat` (default truecolor AND `NO_COLOR=1`). **Assert:** idle CPU `< 0.5%` (target `~0.0%`) and `0` PTY redraw bytes/s when idle. |
| `RT-15` | `F-17` | `M4` | Concurrency / stress | Stress concurrent catalog sync snapshots + rapid Remove-tab query updates under `tokio` multi-thread runtime (and Miri/TSan where applicable). **Assert:** zero panic, zero race, final results match latest `search_gen` + `sync_gen`. |
| `RT-16` | `F-18` | `M4` | Unit / Criterion | Benchmark/test `bodyHeight` layout calc (zero widget rendering), `nucleo` incremental append over 150k synthetic/recorded entries (no UI-thread rebuild), and Workbench repo-count lookup (`O(repos)`, not `O(available)`). **Assert:** keystroke-to-draw budget `< 16 ms` p99. |
| `RT-17` | `F-01` | `M1`/`M2` | Security integration | Spawn child via `rig-exec` with auth path active; child dumps `env` and `/proc/self/environ`. **Assert:** **zero** secret env vars (`RIG_SUDO_PASS` or password value) appear anywhere in env, cmdline, or temp files; temp askpass dir is `0700` and removed on drop. |
| `RT-18` | `F-01` | `M2` | Security integration | Run mock AUR helper + mock `PKGBUILD` `prepare()`/`build()`/`package()` dumping env and parent/sibling `/proc` env. **Assert:** helper/PKGBUILD sees neither `RIG_SUDO_PASS` nor `SUDO_ASKPASS` nor any askpass socket path; password never leaves `SecretString` scope. |
| `RT-19` | `F-01` / R3 | `M1`/`M2` | Unit + mock binary | Test `doas` escalator stub (rejecting `-A`/`-S`, offering `-n` + PTY prompt) and `sudo` wrapper under `env_reset`. **Assert:** `rig-exec` falls back cleanly to interactive PTY prompt for `doas` and wraps `LC_ALL=C` / `DEBIAN_FRONTEND=noninteractive` via `sudo env`. |
| `RT-20` | `F-10` (H-10) | `M2` | Subprocess shim test | Run `rig search --pacman ripgrep` and `rig list --installed --pacman` against read-only `PATH` shim counting invocations (cold cache). **Assert:** zero `flatpak`/`yay`/`paru` calls when `--pacman` is set; zero duplicate `pacman -Sl`, `pacman -Q*`, or `pacman-conf --repo-list` calls per sync. |
| `RT-21` | `F-12` | `M6` | CLI integration + shim | Run `rig __complete remove ''` with warm cache AND with slow fake AUR helper (`sleep 10`). **Assert:** returns in `< 50 ms` from cache alone with **0** live helper/network invocations; when timeout cancels, future drops immediately (no detached `context.Background()` leak). |
| `RT-22` | `F-15` | `M4` | PTY runtime bench | Launch `rig` v2 with warm cache and slow mock `ListRepos` (`sleep 2`). **Assert:** first painted byte arrives in **`< 50 ms`** (target `< 100 ms` hard ceiling), showing cached packages or loading shell without blocking on `ListRepos`. |
| `RT-23` | `F-10`/`F-15` | `M4` | Unit (TEA) | Dispatch `SyncStarted(gen=1)`, then `SyncStarted(gen=2)`, then deliver `SyncDone(gen=2)` followed by stale `SyncDone(gen=1)`. **Assert:** stale `gen=1` payload is ignored; state matches `gen=2`. |
| `RT-24` | `F-11` (RSS) | `M4`/`M5` | PTY runtime bench | Load real warm Arch catalog (plus AUR if enabled) in `rig` v2 release build, inspect `/proc/<pid>/status` `VmRSS` / `VmHWM`. **Assert:** RSS **< 100 MiB** (vs v1's 1,697 MiB), proving single-owner compact storage. |
| `RT-25` | `F-11` / R3 | `M0`/`M4` | Unit + fault injection | Write truncated, bit-flipped, wrong-magic, and wrong-schema-version `rkyv` cache files; also test concurrent atomic `rename(2)` replacement while old reader holds `Mmap`. **Assert:** invalid caches cleanly return `CacheMiss` and trigger rebuild (never panic/UB); old reader sees complete prior generation. |
| `RT-26` | `F-03` | `M1`/`M4` | End-to-end unit | Feed real producer `AppliedChange` events from `rig-exec` straight into `rig-tui` post-tx `update()` (no intermediate synthetic string conversion!). **Assert:** install, upgrade, dependency, and removal changes update UI state immediately; compile-time type prevents string-prefix mismatch. |
| `RT-27` | `F-23` / R3 | `M0`/`M3` | Unit + fault injection | (a) Two processes compete for instance `flock` — releasing lock never unlinks the file, verifying same inode. (b) Test APT lock detection on an **existing unlocked** file vs `fcntl`-locked file (`F_GETLK`). (c) Trigger panic inside `TestBackend`/child-PTY test harness under `panic = "abort"` design to verify panic hook emits `leave_alt_screen` + `disable_raw_mode` + `EndSynchronizedUpdate`. |
| `RT-28` | `F-23`/`F-21` | `M0` | `proptest` / unit | Test single `rig-core::parse_bytes` across SI (`KB`/`MB`/`GB` = `1000^n`) and IEC (`KiB`/`MiB`/`GiB` = `1024^n`) and round-trip formatting. **Assert:** zero divergent unit tables across CLI, search DSL, and UI. |
| `RT-29` | `F-19` (H-11) | `M4`/`M5` | Unit (WCAG/CVD) | Programmatically verify every shipped truecolor theme (`Tokyo Night Night` default + all others): text/status/badge roles `>= 4.5:1` vs `bg`/`surface`/`selection_bg`, `border_ui` & `border_focus` `>= 3.0:1`, Machado deuteranopia/protanopia `ΔE₀₀ >= 10` for status pairs (or explicit SC 1.4.1 icon+label test), pinned `xterm-256` indices have zero `bg`/`surface`/`surface_alt` collisions, and `NO_COLOR=1` uses `Modifier::REVERSED` with zero ANSI colors. |
| `RT-30` | `F-22` | `M4`/`M5` | `TestBackend` + `insta` | Render package list across scroll positions, fuzzy query `"rg"`, long repo names (`[cachyos-v3]`, `[extra-testing]`), and breakpoints `140x40` / `100x30` / `60x20`. **Assert:** column x-offsets remain identical across scroll steps; matched char indices styled differently; repo badges not silently clipped; every key in single `KeyBinding` registry appears in `?` help output. |
| `RT-31` | `F-21` (`F-20`) | `M3`/`M5` | Unit + **[Container Required]** | Test `PreviewReorder` on backends without a validator returns `ValidationStatus::Unverified` (never `true`); test APT parser with non-adjacent duplicate repo entries; test Alpine/DNF/Zypper contracts once implemented (running kernel protection, native solver `--assumeno`/`--dry-run`, honest `Unsupported` for unimplemented rollback). |
| `RT-32` | `no-fake-data` / R3 | `M0`/`M6` | CI gate | (a) Run `scripts/scan.sh` + inspect release binary (`strings` / feature check) to confirm zero demo/placeholder data without `--features demo`. (b) Run `cargo deny check` enforcing `rustsec` floors (`tokio>=1.54.2`, `rkyv>=0.8.18`, `memmap2>=0.9.12`, `rustix>=1.1.6`, `tracing-subscriber>=0.3.24`), banned crates (`bincode`, `tui-textarea`, `wezterm-term`, `directories-next`, `ptyprocess`), and license allowlist (`MPL-2.0`, `Zlib`). |

**Regression test summary:** **32 concrete tests** (`RT-01`–`RT-32`), covering **23/23 findings** (`F-01`–`F-23`), **12/12 brief hypotheses**, `no-fake-data` invariants, security isolation, WCAG/CVD accessibility, and R3 crate/protocol traps.  
*(Environment note: `RT-07`, `RT-11`, and the non-Arch parts of `RT-31` require recorded real distro fixtures or `podman` containers, which are absent on this host.)*

---

## 7. Verification Status: Code Read vs Runtime Measured vs Unverified

| Category | Items | Status |
| --- | --- | --- |
| **Verified by Code Read** | All 12 hypothesis code paths (`H-01`–`H-12`), `F-01` (`RIG_SUDO_PASS`), `F-02` (APT double-count + non-monotonic), `F-03` (prefix mismatch + masking test), `F-04`–`F-09`, `F-12` (`aur.HasPackage` ctx drop), `F-13`–`F-23`, spot-checked directly in `.scratch/rig-v1` | **Verified** |
| **Verified by Runtime Measurement (CachyOS, read-only)** | `./scripts/build.sh` (13 MiB static ELF), `go vet`, `go test -race -count=1 ./...` (25 s, PASS); codebase LOC (41,923 / 111 files); CLI latencies & `PATH`-shim subprocess counts (`search` 26, `list` 18, `__complete remove` 13, `repos list` 5); TUI `first_byte` (1.08–1.22 s), idle CPU (9.20–11.29% default vs 0.00% `NO_COLOR=1`), `VmRSS` (1.70–1.76 GiB) | **Verified** |
| **Unverified / Not Measured** | Live install/upgrade/remove/cleanup transactions (forbidden, no `sudo`); `apt`/`dnf`/`zypper`/`apk`/`snap` runtime behavior (`podman` missing); live progress-bar burst FPS & trailing-output drop rate; in-TUI search p50/p99 latency; `pprof` CPU/heap allocation breakdown per function; `x86_64`/`aarch64-unknown-linux-musl` cross-compile build (targets/toolchains not installed) | **Unverified** |

---

## 8. Cross-Phase Feed Into `DESIGN.md` (Phase R3 Refinements That Shape v2 Fixes)

Key primary-source constraints discovered in Phase R3 that modify the naive v2 fixes:
1. **VT crate (`research-arch-pty.md` §3.1, `research-crates.md` §4.4–4.5):** `vt100 0.18.1` lacks horizontal resize reflow (`grid.rs:141-143`) and `tui-term 0.3.4` pins `vt100 ^0.16.2` (version skew). Choose **`avt 0.21.0`** (1 dep, reflows, `DirtyRows`/`Transcript`) or **`alacritty_terminal 0.26.0`** (17 deps, battle-tested reflow + `FairMutex`), paired with **`pty-process 0.5.4`** (2 deps, Linux-only).
2. **`sudoers` traps (`research-arch-pty.md` §4.6):** `closefrom` defaults to **`3`** (breaks direct `sudo apt-get -o APT::Status-Fd=3` — route via safe wrapper/FIFO or IPC), and `env_reset` strips `LC_ALL`/`DEBIAN_FRONTEND`/`COLUMNS` (pass via `sudo env ...`). `doas(1)` has **no `-A` or `-S`** (must support PTY password entry).
3. **`pacman` CLI realities (`research-arch-pty.md` §4.2):** No machine-readable progress mode; **ignores `NO_COLOR`** (pass `--color never` explicitly); `COLUMNS` overrides `TIOCGWINSZ`; CachyOS `PrettyProgressBar` emits PUA glyphs (`U+EE00..U+EE05`).
4. **Fedora `dnf5` option (`research-arch-pty.md` §4.3):** CLI lacks `--json` progress, but `dnf5daemon-server` exposes typed D-Bus signals (`org.rpm.dnf.v0.*`) consumable via pure-Rust `zbus 6.7.0` with Polkit isolation (great Phase 2+ enhancement).
5. **Rust crate safety floors (`research-crates.md` §2, §6):** Drop `bincode` (`RUSTSEC-2025-0141`) and `tui-textarea` (`ratatui ^0.29`); pin `tokio >= 1.54.2`, `rkyv >= 0.8.18`, `memmap2 >= 0.9.12`, `rustix >= 1.1.6`, `tracing-subscriber >= 0.3.24`; allow `MPL-2.0` (`nucleo`) and `Zlib` (`throbber-widgets-tui`); restore terminal inside panic hook because `panic = "abort"` skips `Drop`.
6. **Palette & CVD fixes (`research-perf-ux.md` §3):** Default to **Tokyo Night (Night)** (`#1a1b26`), fix `text_muted` (`#7b81a7`), `selection_bg` (`#292e42`), and `success` (`green1 #73daca`), and hand-pin `xterm-256` fallback indices.
