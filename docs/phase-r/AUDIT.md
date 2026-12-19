# Audit of white-wolf-err/rig @ 2f290c2d8f4a6d38c53ed586635d888c506af824

## Scope and method

- **Repository audited:** `https://github.com/white-wolf-err/rig` cloned to `/home/atomic/Projects/rig-rs/.scratch/rig-v1` at commit `2f290c2d8f4a6d38c53ed586635d888c506af824` (29 commits total, baseline `v1.0.0`).
- **Host environment:** CachyOS Linux (`ID=cachyos`, `ID_LIKE=arch`), `go version go1.27.4 linux/amd64`, `git 2.56.1`, `expac`/`checkupdates`/`pacman-conf`/`yay`/`paru`/`flatpak` installed, `strace` absent, `podman` absent.
- **Files read in full (code analysis):**
  - Docs & build/packaging: `AGENTS.md`, `README.md` (lines 1–120), `CHANGELOG.md`, `docs/architecture.md`, `docs/handoff.md`, `docs/backends.md`, `go.mod`, `Makefile`, `.github/workflows/ci.yml`, `packaging/nfpm.yaml`, `scripts/build.sh`.
  - Entrypoint & core: `cmd/rig/main.go`, `internal/appmeta/meta.go`, `internal/config/config.go`, `internal/cache/store.go`, `internal/history/{store.go,tracker.go,process_unix.go}`, `internal/netstatus/machine.go`, `internal/search/{matcher.go,query.go}`.
  - Execution engine: `internal/runner/{runner.go,progress.go,interactive.go,pty_linux.go,pty_other.go}`.
  - Backends: `internal/backend/{types.go,detect.go,lock.go,network.go,helpers.go,registry.go,repo_manager.go,doas_linux.go}`, `internal/backend/arch/{provider.go,parsers.go,pacmanconf.go}`, `internal/backend/aur/provider.go`, `internal/backend/apt/{provider.go,parsers.go}`, `internal/backend/dnf/provider.go`, `internal/backend/zypper/provider.go`, `internal/backend/apk/provider.go`, `internal/backend/flatpak/provider.go`, `internal/backend/snap/provider.go`.
  - TUI & App: `internal/app/{model.go,keymap.go,update.go,update_keys.go,update_sync.go,update_tx.go,view.go,layout_variants.go,netstatus.go}`, `internal/ui/theme/theme.go`, `internal/ui/components/{widgets.go,netstatus.go}`, `internal/ui/modals/{confirm.go,progress.go,interactive.go,overlays.go,summary.go}`, `internal/ui/views/{columns.go,install.go,remove.go,updates.go,repos.go}`.
  - CLI: `internal/cli/{parse.go,exec.go,catalog.go,complete.go,format.go,sources.go,fzf.go,resolve.go}`, `internal/cli/run.go` (lines 1–650).
  - Targeted test/cross-check reads: `internal/app/app_test.go` (lines 1515–1560), repo-wide `grep` for `AppliedPackages`, `NO_COLOR`, `createAskpassHelper`, `pacman -Sl`, `bubbles.*progress`, and `backend/arch` imports.
- **Not read in full:** `internal/cli/run.go` (lines 651–1112), `internal/cli/completion_scripts.go`, `completions/*` (line counts only), non-APT/Arch `parsers.go` files, most `*_test.go` files, `scripts/test-podman.sh`, `scripts/test-distrobox.sh`, `.github/workflows/release.yml`, `docs/user-guide.md`.
- **Built and run (non-destructive only):**
  - `./scripts/build.sh`, `go vet ./...`, `go test -race -count=1 ./...` — all exited `0`.
  - Runtime CLI/completion benchmarks with isolated XDG dirs under `.scratch/rig-v1-xdg/` (never touching `~/.config`, `~/.cache`, `~/.local/state`, or host packages): `--version`, `--backends`, `--help`, `search --pacman ripgrep`, `list --installed --pacman`, `info --pacman ripgrep`, `repos list`, `__complete remove ''`, `__complete install --pacman rip`.
  - Subprocess counting via temporary read-only `PATH` shim wrappers (delegating to real binaries; no `strace` installed).
  - Non-destructive TUI launch under Python `pty.openpty()` with `--dry-run`, measuring first-byte latency, idle CPU, PTY read rate, `VmRSS`, and `VmHWM` across default truecolor vs `NO_COLOR=1`. Startup PTY bytes captured at [tui-default-startup.raw](file:///home/atomic/Projects/rig-rs/docs/phase-r/captures/tui-default-startup.raw).
- **Not run and why:**
  - Live package install/upgrade/remove/cleanup transactions on host: forbidden (non-destructive audit; no `sudo`).
  - APT/DNF/Zypper/APK/Snap live runtime tests: `podman` is missing on this host and host is CachyOS.
  - Event-rate measurement during live package-manager progress-bar redraws: requires live transaction or container; static code path confirmed instead.
  - Go `pprof` CPU/heap profiling: not run (no pprof endpoint built into rig v1; RSS/CPU causes beyond observed code paths are noted as hypotheses).

## Feature inventory

| Feature | Status | Evidence |
| --- | --- | --- |
| Static `CGO_ENABLED=0` binary build | complete | `./scripts/build.sh` builds 13 MiB static ELF (`ldd` reports `not a dynamic executable`) |
| Arch/pacman backend (catalog, installed, updates, inspect, dry-run, tx, `pacman.conf` reorder) | partial | Works with `expac`/`pacman`/`pacman-conf`/`checkupdates`; excessive redundant subprocesses (`arch/provider.go:150,223-307,312,819`) |
| AUR backend (`packages-meta-ext-v1.json.gz` ETag cache, RPC v5, `yay`/`paru`) | partial | Works read-only and with helpers; leaks `RIG_SUDO_PASS` into helper/PKGBUILD env (`runner.go:403`, `aur/provider.go:845-852`); `HasPackage` ignores ctx timeout (`aur/provider.go:166`) |
| Flatpak backend (`user`/`system` scopes, remote `--prio=`) | partial | Implemented and detected on host; `PreviewReorder` hardcodes `Validated: true` (`flatpak/provider.go:477`); duplicates `ListInstalled`/`remote-ls` during sync |
| APT/dpkg backend (`99-rig.pref` pins, advisory locks) | partial | Unit tests pass; live runtime **not measured** (no podman); double-counts `Unpacking` + `Setting up` (`progress.go:136-138`, `update_tx.go:745`); no `APT::Status-Fd`; `PreviewReorder` hardcodes `Validated: true` (`apt/provider.go:581`) |
| DNF4/DNF5 backend (`priority=` / `repos.override.d`) | partial | Unit tests pass; live runtime **not measured**; `DryRun` calls `Inspect` per package instead of solver (`dnf/provider.go:240-276`); no `CatalogFastProvider`; `Validated: true` hardcoded (`dnf/provider.go:576`) |
| Zypper backend (XML search/updates, `mr -p`) | partial | Unit tests pass; live runtime **not measured**; `ListBackups`/`RollbackBackup` unimplemented despite docs (`zypper/provider.go:521-527` vs `docs/backends.md:16`); `DryRun` calls `Inspect` per package |
| APK backend (`/etc/apk/repositories` reorder) | partial | Unit tests pass; live runtime **not measured**; `ProtectedPackages` omits running kernel (`apk/provider.go:346-353` vs `docs/backends.md:54`); no `CatalogFastProvider`; `Validated: true` hardcoded |
| Snap backend (store API find, classic flag, disabled rev prune) | partial | Unit tests pass; live runtime **not measured**; live HTTP find on every sync with no cache (`snap/provider.go:79-90`) |
| Non-interactive transaction execution & live progress UI | broken | Line-splitting `\r`/`\n` regex parser (`runner.go:800-831`, `progress.go:41-198`), no progress bar (`modals/progress.go:79-97`), blocking `ch <- msg` (buf 256) (`update_tx.go:511,529`), double-counting (`update_tx.go:745`), 200 ms close timer drops tail (`runner.go:696`), unbounded `res.Lines` (`runner.go:636`), silent 256 KiB scanner stop (`runner.go:804`) |
| Interactive embedded PTY (`charm.land/cvt`) | partial | Resizes dynamically and caps `res.Lines` at 1,000 (`interactive.go:85,146-164,655`); separate duplicated engine from non-interactive; 350 ms close timer (`interactive.go:540`); `res.Lines` still splits on `\r` |
| Optimistic post-transaction UI state update | broken | `applyOptimisticTxOutcome` checks `-`/`+`/`~` prefixes while `runner` emits `installing:`/`upgrading:`/`removing:` (`update_tx.go:838-861` vs `runner.go:639`) |
| `SUDO_ASKPASS` / `doas` privilege elevation | broken (security) | Avoids `/etc/sudoers` edits, but exports plaintext `RIG_SUDO_PASS` into child env including `yay`/`paru`/PKGBUILDs (`runner.go:244,403`, `helpers.go:261`) |
| Omarchy update guard (`00-omarchy-update-guard.hook`) | complete | Default-safe block with explicit `[b]` / `--bypass-omarchy-hook` override (`detect.go:142-144`, `confirm.go:134-160`, `cli/run.go:417-436`) |
| Distro-keyed atomic GOB catalog cache (`schema v5`) | partial | Atomic temp-write + rename and distro isolation (`cache/store.go:100-166`), but 34 MiB on disk expands into ~1.7 GiB RSS with AUR index + Go heap |
| Sharded `fzf` search + inline query DSL | partial | Fast fuzzy match + forgiving DSL (`search/query.go`); allocates new 16 KiB slab per shard per call (`matcher.go:123`); `Match.Positions` computed and never rendered; rebuilds index synchronously on UI thread (`update_sync.go:314-317`) |
| 4-tab TUI + 4 switchable layouts (`modern`, `minimal`, `workbench`, `compact`) | partial | Responsive splitting and `Esc` never quits; jumping column widths on scroll (`views/install.go:110-114`), truncated repo badges (`repoW=10`), no tests in `internal/ui/views` or `internal/ui/theme` |
| Header network telemetry HUD (`reel`/`minimal`/`telemetry`/`static`) | partial | Non-blocking TCP probe & `OSC 4` blending with zero hex; burns **9.2%–11.3% idle CPU** at ~14 redraws/sec when animation is enabled by default |
| History/audit logs + SHA-256 backups + `/proc/<pid>` crash recovery | complete | Synced JSONL + text logs, `active_run.json`, SHA-256 backup verification (`history/store.go`, `history/tracker.go`) |
| Headless CLI + `fzf` picker + 4 shell completions (`zsh`/`bash`/`fish`/`nu`) | partial | Rich subcommands and `tryFastInfo` (469 ms); `rig __complete remove` takes **4.7–4.8 s** (queries live subprocesses before cache); `--pacman` leaks `flatpak`/`yay`/`checkupdates` |
| Theme / `NO_COLOR` / icon fallback | partial | Strict ANSI 0–15 (`theme/theme.go:168-188`); `NO_COLOR` drops idle CPU to 0.00% and disables color/animation cleanly; no custom hex themes |

## Architecture map

```mermaid
flowchart TD
    Main["cmd/rig/main.go<br/>(ParseArgs, DetectSystem, flock, synchronous ListRepos before TUI)"]
    CLI["internal/cli<br/>(run.go, catalog.go, resolve.go, exec.go, complete.go)"]
    App["internal/app<br/>(Bubble Tea v2 Model, Update, View, bodyRenderKey)"]
    UI["internal/ui<br/>(theme ANSI 0-15, components, views, modals)"]
    Search["internal/search<br/>(fzf FuzzyMatchV2 shards + inline DSL)"]
    Cache["internal/cache<br/>(catalog-distro.gob, schema v5)"]
    Net["backend/network.go + internal/netstatus<br/>(5s TCPProber + 66ms HUD state machine)"]
    Multi["backend.MultiProvider + MultiRepoManager"]
    Backends["8 Backends: arch, aur, flatpak, apt, dnf, zypper, snap, apk"]
    History["internal/history<br/>(history.log, operations.log, active_run.json, backups)"]

    subgraph ExecEngines["Multiple Execution Engines"]
        NonInt["runner.RunNonInteractiveWithAuth<br/>(fixed 100x32 PTY, scanLinesOrCR, 20 regexes,<br/>unbounded res.Lines, 200ms close, RIG_SUDO_PASS)"]
        IntPTY["runner.InteractiveSession<br/>(sized PTY + charm.land/cvt, 1000-line cap,<br/>350ms close, separate captureLines)"]
        ExtExec["tea.ExecProcess fallback<br/>(update_tx.go:700-708)"]
        DoasPTY["backend.runDoasWithPTY<br/>(doas_linux.go, separate PTY + raw 'password' match)"]
    end

    Main -->|"subcommand"| CLI
    Main -->|"TUI (after ListRepos)"| App
    CLI --> Multi
    CLI --> Search
    CLI --> Cache
    CLI --> NonInt
    App --> Multi
    App --> Search
    App --> Cache
    App --> UI
    App --> Net --> App
    App -->|"ch (buf 256, blocking send)"| NonInt
    App -->|"notifyCh (buf 1, coalesced)"| IntPTY
    App --> ExtExec
    Multi --> Backends
    Backends -->|"WriteSystemConfig/doas"| DoasPTY
    NonInt --> History
    IntPTY --> History
```

- **Packages & size:** 111 `.go` files, **41,923 total lines** (74 non-test files = 31,655 LOC; 37 test files = 10,268 LOC; 32.44% test/code ratio). `go.mod` has 12 direct and 16 indirect dependencies.
- **Data flow & parsing:** In non-interactive mode, a child process writes to a fixed 100×32 PTY slave (`internal/runner/pty_linux.go:15-17`). A reader goroutine (`runner.go:633-685`) runs `bufio.Scanner` with `scanLinesOrCR`, splitting on both `\n` and `\r` (`runner.go:813-831`), stripping ANSI (`ansi.Strip`), appending every frame to unbounded `res.Lines`, matching 20 regexes in `ParsePacmanLine` (`progress.go:41-198`), and invoking `emit(ev)` synchronously.
- **Concurrency & backpressure:** `launchNonInteractive` (`update_tx.go:511,527-533`) passes `func(ev) { ch <- txProgressMsg{ev: ev} }` over a buffered channel of size 256. Bubble Tea pulls **one event per `Update` cycle** (`update_tx.go:759-767`, `update.go:316-321`), incrementing `m.uiGen++` (`update.go:134`) so `bodyRenderKey` is invalidated and `View()` re-renders on every event. If the reader stalls past 200 ms after process exit, `cmd.Wait()` closes the master FD (`runner.go:692-699`).
- **Interactive mode:** A separate engine (`internal/runner/interactive.go`) wraps `charm.land/cvt` (`cvt.NewSafeEmulator`) with dynamic PTY resizing, a 1-slot coalesced `notifyCh`, a 1,000-line `res.Lines` cap, and a 350 ms post-exit close timeout.
- **Idle tick loop:** By default (`config.go:147-155`), `netstatus.Machine` schedules `netAnimTickMsg` every `66ms` (`internal/netstatus/machine.go:24,504-505`). `bodyRenderKey` caches only the body string (`app/view.go:95-128`), so header composition, `lipgloss.JoinVertical`, `lipgloss.Blend1D(101, ...)`, and Bubble Tea's full-screen cell diff still execute ~14×/sec while idle.
- **Layering leak:** Six UI files and two CLI files import `internal/backend/arch` solely for `FormatBytes`/`FormatCompactBytes`.

## Findings

### Hypothesis verification summary (12 brief hypotheses)

| # | Brief hypothesis | Status | Finding ID |
| --- | --- | --- | --- |
| 1 | PTY output split on `\r`/`\n`, ANSI-stripped, ~25 per-line regexes; redraws become lines | **REFINED** (20 regexes in `progress.go` + 2 in `cli/exec.go`) | F-04 |
| 2 | No real progress bar; only `Installed: 3/10` + raw log tail; bytes/speed/ETA never parsed | **CONFIRMED** | F-06 |
| 3 | PTY reader sends directly to UI channel (`ch <- msg`, buf 256); busy UI stalls child | **CONFIRMED** | F-05 |
| 4 | Every parsed event triggers full `Update` + `View` | **CONFIRMED** (live rate not measured) | F-07 |
| 5 | Progress counter double-counts on apt (`Unpacking` + `Setting up`), can exceed total | **CONFIRMED** (static; no podman) | F-02 |
| 6 | Full output unbounded in memory; UI log pane capped at 500 filled with redraw frames | **REFINED** (interactive caps `res.Lines` at 1,000) | F-08 |
| 7 | 200 ms post-exit timer force-closes PTY reader, dropping trailing output | **REFINED** (200 ms non-interactive; 350 ms interactive) | F-09 |
| 8 | Two different execution engines: regex non-interactive vs VT interactive | **CONFIRMED** (+ 2 more PTY/exec paths) | F-13 |
| 9 | Fixed 100×32 PTY regardless of pane size | **REFINED** (non-interactive & `validateDoasPassword`; interactive resizes) | F-14 |
| 10 | Listing installed runs 8+ sequential subprocesses; `pacman -Sl` in ≥3 places | **CONFIRMED** (10 seq calls; 3 `pacman -Sl` sites; 26 total in `search`) | F-10 |
| 11 | Colors limited to ANSI 0–15 by explicit "never hardcode hex" rule | **REFINED** (HUD dot uses `OSC 4` truecolor blend, zero hex) | F-19 |
| 12 | ~42k lines Go across 8 backends, 4 layouts, 4 completions, net HUD, history/audit | **CONFIRMED** (41,923 LOC across 111 files) | F-20 |

---

### F-01: Plaintext sudo password (`RIG_SUDO_PASS`) leaked into unprivileged helper/PKGBUILD environment *(NEW)*
- **Severity:** Critical
- **Status:** CONFIRMED (static)
- **Evidence:**
  - `internal/runner/runner.go:244`: `askBody := "#!/bin/sh\nexec printf '%s\\n' \"$RIG_SUDO_PASS\"\n"`
  - `internal/runner/runner.go:402-404`:
    ```go
    if askpassPath != "" && sudoPass != "" && !useDoas {
        cmd.Env = append(cmd.Env, "SUDO_ASKPASS="+askpassPath, "RIG_SUDO_PASS="+sudoPass)
    }
    ```
  - `internal/backend/aur/provider.go:845-852,873-880`: AUR commands invoke `yay`/`paru` with `NeedsRoot: false, NeedsSudoAuth: !p.isRoot()`.
  - `internal/backend/helpers.go:261,304`: also injects `RIG_SUDO_PASS` into `sudo -A` env.
  - `internal/app/model.go:154`: `sudoPass string` retained in memory for the session with no zeroing.
- **Root cause:** Using an environment variable (`RIG_SUDO_PASS`) as the IPC channel to `SUDO_ASKPASS` instead of a short-lived private socket/pipe fd or interactive PTY elevation, and passing that env directly to unprivileged AUR helpers.
- **User-visible effect:** `yay`/`paru` execute arbitrary `PKGBUILD` shell functions (`prepare()`, `build()`, `check()`, `package()`) as the user with `RIG_SUDO_PASS` readable in env and `/proc/<pid>/environ`. Any malicious or verbose build script/tool exposes the user's sudo password.
- **Suggested direction:** Never pass credentials in child process environment variables. Use a scoped `0700` askpass Unix domain socket or inherited secret pipe fd consumed strictly by the askpass binary (or prompt directly in the single PTY / per-elevation helper without exposing the secret to AUR build processes).

### F-02: Progress counter double-counts on APT and can exceed total or go backwards *(Hypothesis #5)*
- **Severity:** Critical
- **Status:** CONFIRMED (static; live APT install not run — `podman` missing)
- **Evidence:**
  - `internal/runner/progress.go:44,134-151`: `rePkgStepPlain` matches both `unpacking` and `setting up`, mapping both to `act = "installing"` and emitting `EventPkgProgress` with `Current: 0, Total: 0`.
  - `internal/runner/runner.go:638-650`: `seenApplied` deduplicates `res.AppliedPackages`, but `emit(ev)` fires unconditionally for every matching line.
  - `internal/app/update_tx.go:738-749`:
    ```go
    if ev.Current > 0 {
        m.progress.Processed = ev.Current
    } else {
        m.progress.Processed++
    }
    ```
    No deduplication by package and no clamp to `m.progress.TotalPackages` (unlike `Downloaded` at `update_tx.go:735-737`). Also `ev.Current > 0` overwrites without monotonicity check across multi-step runs.
- **Root cause:** Treating unstructured prose lines as stateless increment events instead of keyed per-package state machines or structured machine-readable status streams (`APT::Status-Fd`).
- **User-visible effect:** On Debian/Ubuntu, installing N packages counts ~2N+ (`Installed: 12/6`); multi-step transactions can reset `Processed` backwards.
- **Suggested direction:** Use `APT::Status-Fd` / `dpkg --status-fd` where available; track progress per canonical package key with phase transitions (`downloading` -> `unpacking` -> `configuring` -> `done`), enforcing monotonic `finished <= total`.

### F-03: `applyOptimisticTxOutcome` prefix mismatch silently drops runner's `AppliedPackages` *(NEW)*
- **Severity:** Critical
- **Status:** CONFIRMED (static + test-fixture inspection)
- **Evidence:**
  - Producers emit `<action>:<name>`: `internal/runner/runner.go:639` (`entry := ev.PkgAction + ":" + ev.PkgName`), `internal/runner/interactive.go:660`, `internal/ui/modals/summary.go:142` (`strings.Cut(entry, ":")`), `internal/cli/exec.go:433`.
  - Consumer checks `-`/`+`/`~`: `internal/app/update_tx.go:838-861`:
    ```go
    case strings.HasPrefix(item, "-"):
    ...
    case strings.HasPrefix(item, "+"), strings.HasPrefix(item, "~"):
    ```
  - Caller `internal/app/update.go:493` also passes `m.ptyTargets` formatted `"install:<target>"`/`"remove:<target>"` (`model.go:966`).
  - Masked by unit test `internal/app/app_test.go:1530`, which passes synthetic `AppliedPackages: []string{"-beta"}`.
- **Root cause:** Untyped stringly-typed `AppliedPackages []string` contract shared across packages without a structured domain type.
- **User-visible effect:** Cascaded/dependency installs, upgrades, and removals reported by `runner` are silently ignored in optimistic post-tx state updates; UI shows stale installed/available status until background re-sync finishes.
- **Suggested direction:** Replace `[]string` with a typed enum/struct (`AppliedChange { op: TxOp, pkg: PackageName }`) shared across runner, history, CLI, and UI.

### F-04: Output split on `\r`/`\n`, ANSI-stripped, and matched with 20+ per-line regexes *(Hypothesis #1)*
- **Severity:** High
- **Status:** REFINED (20 regexes in `progress.go` + 2 in `cli/exec.go` = 22 total, not ~25)
- **Evidence:**
  - `internal/runner/runner.go:800-831`: `scanLinesOrCR` splits on `b == '\n' || b == '\r'`; `scanOutput` calls `strings.TrimSpace(ansi.Strip(scanner.Text()))`.
  - `internal/runner/progress.go:41-63`: 20 compiled regexes (7 progress/phase/download + 13 summary size regexes); `internal/cli/exec.go:397-400`: 2 additional regexes (`reAptCounts`, `reDnfAction`).
- **Root cause:** Trying to turn cursor-addressed terminal output into plain lines instead of feeding raw PTY bytes to a virtual terminal emulator and keeping structured event parsing orthogonal.
- **User-visible effect:** Every carriage-return redraw frame from pacman/curl/apt/dnf/progress bars is parsed as a brand-new log line, polluting logs and multiplying regex/UI work.
- **Suggested direction:** Feed raw PTY bytes directly to a single VT emulator for display; derive progress strictly from machine-readable status fds (`APT::Status-Fd`) or dedicated stateful byte/CSI parsers that update state in place without emitting redraw frames as log lines.

### F-05: Blocking send on bounded UI channel (`ch <- msg`, buffer 256) stalls PTY reader and child *(Hypothesis #3)*
- **Severity:** High
- **Status:** CONFIRMED (static)
- **Evidence:**
  - `internal/app/update_tx.go:511`: `ch := make(chan tea.Msg, 256)`
  - `internal/app/update_tx.go:527-530`:
    ```go
    res := runner.RunNonInteractiveWithAuth(..., func(ev runner.ProgressEvent) {
        ch <- txProgressMsg{ev: ev}
    })
    ```
  - `internal/app/update.go:316-321`: `waitProgressCmd(m.progressCh)` is only re-armed if `m.modal == ModalProgress`.
- **Root cause:** Pushing unbounded event streams directly into a fixed-size MPSC channel via a blocking send on the PTY reader goroutine instead of latest-state snapshots (`watch` / atomic dirty flag) or bounded coalescing.
- **User-visible effect:** When the UI falls behind during bursty package output (or leaves `ModalProgress`), the 256-slot buffer fills, the PTY reader blocks, the kernel PTY buffer fills, and the package manager itself stalls mid-transaction (plus deadlock risk with `<-readDone` on exit at `runner.go:698`).
- **Suggested direction:** Decouple PTY reader completely from UI rendering: drain PTY bytes at full speed into a bounded ring buffer / VT screen behind a snapshot/watch channel (`tokio::sync::watch` or `AtomicBool` dirty flag) that never blocks the reader.

### F-06: No progress bar in UI; download bytes, speed, and ETA never parsed *(Hypothesis #2)*
- **Severity:** High
- **Status:** CONFIRMED (static)
- **Evidence:**
  - `grep -rn "bubbles.*progress"` returns no matches.
  - `internal/ui/modals/progress.go:79-97`: renders only text counters (`fmt.Sprintf("%s: %d/%d", ...)`, `"Downloaded: %d/%d"`, `"Hooks: %d/%d"`), spinner (`st.Spinner.View()`), and up to 18 raw lines (`visibleTail`, line 196).
  - `internal/runner/progress.go:31-39`: `ProgressEvent` contains no `Bytes`, `TotalBytes`, `Speed`, or `ETA` fields; `ParsePacmanLine` never parses transfer rates or bytes (summary sizes are parsed only after completion in `ParseTransactionStats` at `progress.go:346-520`).
- **Root cause:** `ProgressEvent` models only coarse package counts/text lines, and `--noprogressbar` is even passed to pacman (`internal/backend/arch/provider.go:521,538,555,573,591,760`).
- **User-visible effect:** Users downloading large updates see no progress bar, no throughput, no downloaded/total bytes, and no honest ETA — only a spinner and scrolling text.
- **Suggested direction:** Emit real byte/count signals where backends provide them (`APT::Status-Fd`, pacman without `--noprogressbar` or `libalpm` callbacks, etc.) and render honest sub-cell progress bars + measured speed/ETA, falling back to an indeterminate indicator + live VT output when no numeric signal exists.

### F-07: Every parsed event triggers full `Update` + `View` bypassing `bodyRenderKey` *(Hypothesis #4)*
- **Severity:** High
- **Status:** CONFIRMED (static; live burst FPS not measured — no podman/mutation)
- **Evidence:**
  - `internal/app/update_tx.go:759-767` (`waitProgressCmd` reads 1 msg), `internal/app/update.go:316-321` (re-arms immediately), `internal/app/update.go:134` (`m.uiGen++` executes before `txProgressMsg` handling, invalidating `bodyRenderKey`).
  - Only `netAnimTickMsg`, `netProbeScheduleMsg`, and `netProbeDoneMsg` (`update.go:104-132`) avoid `m.uiGen++`.
- **Root cause:** Push-per-event architecture without frame pacing or coalescing.
- **User-visible effect:** During rapid package output or progress redraws, CPU spikes from full `Update` + `View` + terminal buffer diffing on every emitted line/frame instead of capping at ~30–60 FPS.
- **Suggested direction:** Pull latest state snapshots on a frame-paced render loop (dirty flag, capped at 60 fps, ~0% CPU when idle).

### F-08: Unbounded `res.Lines` in non-interactive runner; 500-entry UI log filled with redraw frames *(Hypothesis #6)*
- **Severity:** High
- **Status:** REFINED (`InteractiveSession` caps `res.Lines` at 1,000; non-interactive is unbounded)
- **Evidence:**
  - `internal/runner/runner.go:636`: `res.Lines = append(res.Lines, line)` — unbounded slice containing every `\r` redraw frame.
  - `internal/app/update_tx.go:712-715`: `m.progress.RawLines` capped at `500` entries (also filled with redraw frames).
  - `internal/runner/interactive.go:654-657`: caps `res.Lines` at `1000`, though `captureLines` (`interactive.go:636`) still splits on `\r` so redraw frames displace real errors.
  - `internal/runner/interactive.go:92`: `emu.SetScrollbackSize(5000)`.
- **Root cause:** Appending `\r`-split frames into `[]string` slices instead of bounded byte/scrollback ring buffers in a VT emulator.
- **User-visible effect:** Long upgrades grow `res.Lines` without bound in memory; meanwhile the 500-line UI tail fills with duplicate redraw lines, pushing actual warnings/errors out of view.
- **Suggested direction:** Use a fixed-capacity ring buffer for raw log/scrollback (e.g., 5,000–10,000 rows in the VT emulator) and stream full logs to disk if audit persistence is needed.

### F-09: Post-exit timer (200 ms / 350 ms) force-closes PTY reader, dropping trailing output *(Hypothesis #7)*
- **Severity:** High
- **Status:** REFINED (200 ms non-interactive; 350 ms interactive)
- **Evidence:**
  - `internal/runner/runner.go:692-699`:
    ```go
    case <-time.After(200 * time.Millisecond):
        _ = reader.Close()
        <-readDone
    ```
  - `internal/runner/interactive.go:537-543`: same pattern with `350 * time.Millisecond` (`s.clearMaster(master); <-readDone`).
- **Root cause:** Fixed arbitrary wall-clock timer instead of non-blocking `poll`/EOF drain loop with grandchild-fd detection (and compounded by blocking `emit` in `readDone`).
- **User-visible effect:** Slow-draining final error messages, summaries, or hook outputs can be truncated right as a transaction fails or completes.
- **Suggested direction:** Drain until `EIO`/`EOF` (with an idle-timeout only when no bytes arrive for a grace period while a grandchild holds the slave fd open), never cutting off active reads, and ensure the reader never blocks on UI.

### F-10: Redundant sequential subprocess storms (10 calls for `ListInstalled`, 3 `pacman -Sl` sites, 26 total in `search`) *(Hypothesis #10)*
- **Severity:** High
- **Status:** CONFIRMED (static + live `PATH`-shim measurement on CachyOS)
- **Evidence:**
  - `internal/backend/arch/provider.go:223-307` (`ListInstalled`) runs **10 sequential subprocesses** (`pacman -Q`, `-Qeq`, `-Qdq`, `-Qmq`, `-Qdtq`, `pacman-conf HoldPkg`, `pacman -Qoq`, `pacman-conf --repo-list`, `pacman -Sl`, `expac -Q`).
  - `pacman -Sl` appears at 3 separate sites: `arch/provider.go:150`, `312`, and `819`.
  - Measured via PATH shim on CachyOS (`rig search --pacman ripgrep`, cold cache): **26 subprocesses**, **3,860–5,060 ms** — including `pacman-conf --repo-list` ×4, `pacman -Sl` ×3, `pacman -Q`/`-Qeq`/`-Qdq` ×2 each, `flatpak` ×3 (despite `--pacman`), and `checkupdates` (syncing `checkup-db`).
  - `rig list --installed --pacman`: **18 subprocesses**, **5,690–5,808 ms** — including `flatpak list` and `yay -Sl aur --color never` (despite `--pacman`).
  - `internal/backend/aur/provider.go:478-483` also runs `pacman -Qm/-Qeq/-Qdq` during `SyncAllFast`; `apt`, `dnf`, and `apk` do not implement `CatalogFastProvider` so `SyncAllFast` duplicates `ListInstalled`/`ListUpdates`.
- **Root cause:** No shared per-sync context/query cache and no native library/direct DB reads; `MultiProvider` calls `ListRepos`, `ListAvailable`, `ListInstalled`, and `ListUpdates` independently and `cli/run.go:60-62` fetches all repos unconditionally even when a single backend flag is set.
- **User-visible effect:** 3.9–5.8 second cold CLI commands and sluggish syncs even with `expac` installed.
- **Suggested direction:** Deduplicate subprocess queries via a per-sync snapshot (or direct `libalpm`/DB parsing where appropriate), scope `--pacman`/source flags strictly to the requested backend, and implement fast-path catalog interfaces across all backends.

### F-11: Huge idle CPU (9.2%–11.3%) and 1.7 GiB RSS in default TUI *(NEW)*
- **Severity:** High
- **Status:** CONFIRMED (measured on CachyOS)
- **Evidence:**
  - Measured on warm cache (`catalog-cachyos.gob` = 34 MiB, `aur-meta.json.gz` = 14.8 MiB / 130,647 entries) at 120×34 PTY after sync settled (`last_big=5.8s`):
    - **Default (truecolor, HUD anim ON):** window 1 **9.20% CPU**, 14.2 PTY reads/s (1,849 B), **VmRSS 1,697.0 MiB**; window 2 **11.29% CPU**, 13.7 PTY reads/s (1,785 B), **VmRSS 1,697.2 MiB**.
    - **`NO_COLOR=1` (HUD anim OFF):** window 1 **0.00% CPU**, 0.0 PTY reads/s (0 B), **VmRSS 1,756.3 MiB**; window 2 **0.00% CPU**, 0.0 PTY reads/s (0 B), **VmRSS 1,756.3 MiB**.
  - Code contributors: `config.go:147-155` enables 66 ms HUD animation (`netstatus/machine.go:24`) by default; `components/netstatus.go:244` computes `lipgloss.Blend1D(101, fg, bg)` every frame; `app/view.go:124-126` re-joins the full frame string and Bubble Tea diffs the full 120×34 cell grid ~14×/sec; catalog data is replicated across `m.available`, `m.byPkgName`, `m.availIdx` (`util.Chars` + `nameLower` + `descLower`), `aur.metaByName`, and `aur.aurNames`. *(Note: exact CPU/RSS split per function is hypothesis — `pprof` was not run.)*
- **Root cause:** Always-on 15 FPS animation timer in default config + full-screen string re-join/diff per tick + storing multiple full uncompressed Go struct/rune copies of ~150k+ packages in GC-scanned heap.
- **User-visible effect:** Battery drain and fan spin while sitting idle in a package manager; 1.7 GiB RAM consumed for a 48.8 MiB disk cache (35×–50× amplification).
- **Suggested direction:** Event-driven loop with zero always-on animation timers by default (~0% idle CPU); compact arena/string-interned or mmap'd catalog (`rkyv`/`memmap2` or compact Rust structs without duplicating 5 copies).

### F-12: `rig __complete remove` takes 4.7–4.8 s and ignores `1800ms` timeout *(NEW)*
- **Severity:** High
- **Status:** CONFIRMED (measured on CachyOS + static)
- **Evidence:**
  - Measured: `rig __complete remove ''` = **4,673.0 ms** (4,833.7 ms under shim, **13 subprocesses** including `flatpak list`, all 10 `arch.ListInstalled` calls, `yay -Sl aur --color never`, and `pacman-conf`).
  - `rig __complete install --pacman rip` = **523.1 ms** (still noticeable on Tab).
  - `internal/cli/complete.go:477-492` calls `env.Provider.ListInstalled(fastCtx)` **before** falling back to `env.CacheStore.Load()`.
  - `internal/backend/aur/provider.go:166`: `HasPackage` calls `p.ensureIndexLoaded(context.Background(), true)`, discarding `fastCtx`'s 1,800 ms deadline and running `yay -Sl aur --color never` uncancelled!
- **Root cause:** Completion fast-path hits live multi-backend subprocesses first and drops `context.Context` inside `aur.HasPackage`.
- **User-visible effect:** Pressing Tab after `rig remove` freezes the user's shell for ~5 seconds.
- **Suggested direction:** Make completions strictly cache-first (sub-50 ms target) with proper deadline propagation into every backend call and no remote/helper invocations during Tab completion.

### F-13: Four fragmented execution / PTY paths *(Hypothesis #8)*
- **Severity:** High
- **Status:** CONFIRMED (static)
- **Evidence:**
  - Non-interactive regex PTY runner: `internal/runner/runner.go:459-746`.
  - Interactive `charm.land/cvt` PTY session: `internal/runner/interactive.go:38-698`.
  - External `tea.ExecProcess` fallback: `internal/app/update_tx.go:700-708`.
  - Separate `doas` PTY allocator & runner: `internal/backend/doas_linux.go:19-119` (`openElevatePTY`, matches raw `"password"` substring at line 87 with unbounded `ptyBuf` at line 85).
- **Root cause:** Bolt-on interactive PTY support added beside the original line-regex engine rather than unifying both modes on one VT-backed PTY engine.
- **User-visible effect:** Divergent sizing, truncation, progress, cancellation, and error behavior across modes; maintenance bugs (e.g., F-07, F-08, F-09) fixed in one path and left broken in another.
- **Suggested direction:** One unified PTY + VT emulator engine for both default and interactive execution, with structured progress events layered alongside the raw VT view.

### F-14: Fixed 100×32 PTY in non-interactive runner and `doas` validator *(Hypothesis #9)*
- **Severity:** Medium
- **Status:** REFINED (interactive `InteractiveSession` does size dynamically and forward `Resize`)
- **Evidence:**
  - `internal/runner/pty_linux.go:15-17`: `func openPTY() ... { return openPTYWithSize(100, 32) }`, used by `runner.go:529` and `runner.go:134`.
  - `internal/runner/interactive.go:85,146-164,443` passes pane `(cols, rows)` and calls `resizePTY`.
- **Root cause:** `RunNonInteractive` never accepts pane dimensions or `WindowSizeMsg` resize callbacks.
- **User-visible effect:** Wrapped/clipped lines and broken column widths when viewing non-interactive command output on panes wider or narrower than 100 columns.
- **Suggested direction:** Always allocate PTYs at actual embedded pane dimensions and propagate `SIGWINCH`/`TIOCSWINSZ` on every resize.

### F-15: TUI blocks 1.1–1.2 s before first byte due to synchronous `ListRepos` in `main()` *(NEW)*
- **Severity:** High
- **Status:** CONFIRMED (measured on CachyOS + static)
- **Evidence:**
  - `cmd/rig/main.go:163-166`: synchronously runs `repoMgr.ListRepos(context.Background())` before `tea.NewProgram(m).Run()`.
  - Measured `rig repos list`: **1,255.1 ms** (5 subprocesses incl. `pacman -Sl` + `flatpak remote-ls --user/--system`).
  - Measured TUI `first_byte`: **1,188.7 ms** (default) and **1,216.3 ms** (`NO_COLOR=1`); even with warm cache **1,077.7–1,218.7 ms**.
- **Root cause:** Validating optional `--source` flags upfront using full live repo listing (including package counts from `pacman -Sl` and `flatpak remote-ls`) even when `--source` is unset.
- **User-visible effect:** >1 second blank terminal delay on every TUI launch before the alternate screen even paints.
- **Suggested direction:** Render the TUI immediately from cached state (<50 ms first frame); defer repo discovery/validation to async startup or only invoke it when `--source` names an unknown repo.

### F-16: Silent output loss on lines > 256 KiB (`scanner.Err()` ignored) *(NEW)*
- **Severity:** High
- **Status:** CONFIRMED (static)
- **Evidence:**
  - `internal/runner/runner.go:801-810`:
    ```go
    scanner := bufio.NewScanner(r)
    scanner.Split(scanLinesOrCR)
    buf := make([]byte, 0, 16*1024)
    scanner.Buffer(buf, 256*1024)
    for scanner.Scan() { ... }
    // scanner.Err() never checked
    ```
  - `internal/runner/interactive.go:643`: `if acc.Len() < 8192` silently truncates lines > 8 KiB in `res.Lines`.
- **Root cause:** Using `bufio.Scanner` for raw binary/VT PTY streams without error handling.
- **User-visible effect:** Any pathological command output > 256 KiB without `\r`/`\n` silently kills scanning for the rest of the transaction, losing all subsequent progress and error diagnostics.
- **Suggested direction:** Stream raw byte chunks directly (`read()` into fixed buffer) to the VT parser without line-length limits.

### F-17: Data race in `runRemoveSearchCmd` closure capturing `*Model` *(NEW)*
- **Severity:** Medium
- **Status:** CONFIRMED (static)
- **Evidence:**
  - `internal/app/update_sync.go:406-422`: `func (m *Model) runRemoveSearchCmd() tea.Cmd` returns `func() tea.Msg { matches := m.filterRemoveMatches(ctx, q) ... }`.
  - `filterRemoveMatches` (`update_sync.go:424-437`) reads `m.instIdx`, `m.installed`, and `m.removeFilter` on a background goroutine while `applySnapshot` mutates those fields on the UI goroutine. Contrast with `runInstallSearchCmd` (`update_sync.go:398-402`), which snapshots `idx` and `opts` before launching.
- **Root cause:** Inconsistent snapshotting between Install and Remove async search commands.
- **User-visible effect:** Potential race/panic or wrong orphan filter results if typing in Remove search concurrently with sync completion. (Note: `go test -race` passed, indicating existing tests do not hit this concurrent interleaving.)
- **Suggested direction:** Snapshot immutable search index + filter options before spawning search work; in Rust, ownership/Arc prevents this at compile time.

### F-18: UI-thread synchronous index rebuilds, full-catalog scans inside `View()`, and unpooled slabs *(NEW)*
- **Severity:** Medium
- **Status:** CONFIRMED (static)
- **Evidence:**
  - `internal/app/update_sync.go:303-318`: `refreshCatalogIndexesAndMatches` runs `search.NewIndex(m.available)`, `search.NewIndex(m.installed)`, and two searches synchronously inside `Update()`.
  - `internal/app/layout_variants.go:295-301`: `renderWorkbenchRail` loops over all of `m.available` inside `View()` per repo when `r.PackageCount == 0`.
  - `internal/app/model.go:841-845`: `bodyHeight` calls `m.renderChromeTop(w, h)` (rendering full header + network HUD + filter bar) solely to count `\n` lines on every cursor move/clamp.
  - `internal/search/matcher.go:123`: `slab := util.MakeSlab(16*1024, 2048)` allocates a fresh slab per shard per `Search()` (contradicting `AGENTS.md:42` "pooled Slabs").
  - `internal/app/update_tx.go:663-670`: finished interactive PTY modal calls `m.interactiveSess.Viewport(0)` (full `cvt` render) inside `j`/`k` key handler, then `View()` renders it again.
- **Root cause:** Mixing layout computation, indexing, and metadata aggregation into Bubble Tea's synchronous `Update`/`View` path.
- **User-visible effect:** Noticeable hitches on sync completion, Workbench mode redraws on large catalogs, and unnecessary allocation pressure during typing.
- **Suggested direction:** Build search indexes off the UI thread, precompute per-repo counts once per sync, derive layout heights from pure arithmetic (never by rendering widgets), and use incremental background matching (`nucleo`).

### F-19: Theme restricted to ANSI 0–15 by explicit "never hardcode hex" rule *(Hypothesis #11)*
- **Severity:** Medium
- **Status:** REFINED (theme/views/modals strictly ANSI 0–15; header HUD dot uses `OSC 4` truecolor blend with zero hex)
- **Evidence:**
  - `AGENTS.md:85`: *"never hardcode custom hex palettes that clash with the user's terminal theme."*
  - `internal/ui/theme/theme.go:168-188`: exclusively `lipgloss.Blue`, `Cyan`, `BrightBlack`, `Black`, `White`, `BrightWhite`, `BrightCyan`, `Green`, `Red`, `Yellow`, `Magenta`, `NoColor{}`.
  - Exception: `internal/app/netstatus.go:191-195` queries `OSC 4` indices 1/2/3/4/6 and `internal/ui/components/netstatus.go:144-147,237-249` blends truecolor shades for the HUD dot only.
- **Root cause:** Policy choice prioritizing terminal palette inheritance over controlled surface layering and guaranteed WCAG contrast.
- **User-visible effect:** Flat visual hierarchy (no subtle surface elevation or muted tones independent of user terminal themes), unpredictable contrast on arbitrary ANSI-16 schemes (e.g., `BrightBlack` readability varies wildly), and mismatched truecolor HUD dot vs ANSI-16 body.
- **Suggested direction:** Ship curated, contrast-verified truecolor semantic palettes (with `terminal` / ANSI-16 inheritance mode and `NO_COLOR` support retained as explicit options).

### F-20: Large scope/LOC (~42k Go lines) relative to core reliability *(Hypothesis #12)*
- **Severity:** Medium
- **Status:** CONFIRMED (measured)
- **Evidence:** 111 `.go` files, **41,923 total LOC** (31,655 non-test + 10,268 test; 32.44% test/code ratio) spanning 8 backends, 4 layouts, 4 shell completions (489 lines in `completions/`), network HUD (1,877 LOC incl. tests), and history/audit (1,064 LOC). See package breakdown in Measurements.
- **Root cause:** Expanding horizontally across distros, layouts, HUD animations, and shell integrations before fixing core PTY/progress/backpressure/credential architecture.
- **User-visible effect:** Bugs and doc drift accumulate across unexercised backends/layouts (F-21, F-22).
- **Suggested direction:** Scope v2 cleanly around rock-solid core execution + primary backends first (`pacman`/`aur`, `apt`, `dnf`), one cohesive layout with responsive breakpoints, and zero non-essential animated chrome.

### F-21: Cross-distro correctness & docs-vs-code drift *(NEW)*
- **Severity:** Medium
- **Status:** CONFIRMED (static)
- **Evidence:**
  - `apt/provider.go:581`, `dnf/provider.go:576`, `zypper/provider.go:502`, `apk/provider.go:388`, `flatpak/provider.go:477`: hardcode `Validated: true` in `PreviewReorder` without invoking any validator.
  - `apk/provider.go:346-353`: `ProtectedPackages` omits the running kernel (contradicts `docs/backends.md:54`).
  - `zypper/provider.go:521-527`: `ListBackups` returns `nil, nil` and `RollbackBackup` always errors (contradicts `docs/backends.md:16`).
  - `dnf/provider.go:240-276`, `zypper/provider.go:243-278`: `DryRun` runs per-package `Inspect` instead of native solver dry-run (`--assumeno`/`--dry-run`).
  - Four inconsistent byte-unit parsers: `runner/progress.go:328-336`, `backend/arch/parsers.go:397-406`, `search/query.go:726-742` treat `kb`/`mb`/`gb` as `1024^n`, whereas `backend/helpers.go:115-130` treats them as `1000^n`.
  - `internal/backend/apt/parsers.go:69-79`: `seen[name]` tracks only the last index for `name`, allowing duplicates if the same repo appears non-adjacently.
- **Root cause:** Implementing 8 backends in parallel without shared contracts/validators or live container runs on every path.
- **User-visible effect:** False "Configuration validated" badges, missing kernel protection on Alpine, broken rollback claims on openSUSE, inaccurate DNF/Zypper dry-runs, and skewed size filters/displays.
- **Suggested direction:** Mark unvalidated backends honestly (`Validated: false` / "not verified"), centralize unit parsing, and gate backend claims on real container tests.

### F-22: UX/visual defects — discarded fuzzy highlights, jumping columns, truncated repos, help drift *(NEW)*
- **Severity:** Medium
- **Status:** CONFIRMED (static)
- **Evidence:**
  - `internal/search/matcher.go:138-148` computes `Match.Positions`, never rendered by `internal/ui/views/install.go` or `remove.go`.
  - `internal/ui/views/install.go:110-114`, `remove.go:94-98`, `updates.go:75-79`, `repos.go:50-55` compute `nameW` from only visible rows, causing horizontal column jitter while scrolling.
  - `internal/ui/views/install.go:140`: fixed `repoW = 10` truncates `[cachyos-v3]`, `[extra-testing]`, etc.
  - `internal/ui/views/repos.go:101-120`: ignores pane width/height (hard line truncation, no wrapping).
  - `internal/ui/modals/overlays.go:428-449`: hardcoded `helpShortcutPairs` omits `Ctrl+Space` in search mode and `b` Omarchy bypass in Confirm (`update_keys.go:264,441`).
- **Root cause:** Ad-hoc per-view rendering logic and manual help tables instead of shared table layout and single-source-of-truth keymap.
- **User-visible effect:** Columns jump horizontally during scroll, matched characters aren't highlighted, repo names clip, and shortcut help is incomplete.
- **Suggested direction:** Drive footer hints and help modal from one keymap registry; use stable width budgets; highlight fuzzy match indices; wrap detail panes to actual width.

### F-23: Misc reliability, locking, duplication, and test gaps *(NEW)*
- **Severity:** Low
- **Status:** CONFIRMED (static)
- **Evidence:**
  - `cmd/rig/main.go:396`: `os.Remove(lockPath)` on flock unlock allows racing processes to lock distinct inodes.
  - `cmd/rig/main.go:245`: signal handler sleeps 150 ms then calls `os.Exit` without waiting for child teardown.
  - `internal/backend/lock.go:41`: stale `db.lck` fallback blames unrelated running processes (`checkupdates`, `rpm`, `dnf`, etc.).
  - `internal/backend/aur/provider.go:573`: spawns `vercmp` once per foreign package in a loop when no AUR helper is installed.
  - `internal/app/update_keys.go:117,502,514` & `update_tx.go:397`: ignore `config.Save` errors; `internal/backend/arch/provider.go:634` uses `context.Background()`.
  - `internal/runner/runner.go:204-218`: `createAskpassHelper` is dead code (only called by `runner_test.go:20`); `createAskpassScript` duplicated in `backend/helpers.go:297-310`; `reconcileInstalledStatus` duplicated in 3 packages (`arch/provider.go:187`, `app/update_sync.go:214`, `cli/catalog.go:159`); 6 UI files + 2 CLI files import `internal/backend/arch` for `FormatBytes`/`FormatCompactBytes`.
  - `internal/appmeta`, `internal/ui/theme`, `internal/ui/views` have zero unit tests (`[no test files]`).
  - `internal/runner/runner.go:658`: `time.After(30ms)` sleeps inside the PTY reader goroutine on confirm prompts.
- **Root cause:** Iterative growth without shared utility crate/package or strict architectural boundaries.
- **User-visible effect:** Minor edge-case races, silent config-save failures, slow helperless AUR update checks, and harder maintenance.
- **Suggested direction:** Never unlink flock files; move shared formatting/reconciliation helpers to core; handle errors explicitly; add snapshot/unit tests for UI views and theme contrast.

## Measurements

### Codebase size (Go LOC)

Measured via Python walk of `.scratch/rig-v1` (excluding `.git/`): **74 non-test files (31,655 LOC) + 37 test files (10,268 LOC) = 111 files, 41,923 total LOC** (test-to-code ratio: **32.44%**). `go.mod`: **12 direct, 16 indirect** dependencies. `completions/`: **489 lines** (`_rig` 285, `rig.bash` 95, `rig.fish` 65, `rig.nu` 44).

| Package | Src files | Src LOC | Test files | Test LOC | Total |
| --- | ---: | ---: | ---: | ---: | ---: |
| `cmd/rig` | 1 | 398 | 1 | 309 | 707 |
| `internal/app` | 9 | 5,287 | 2 | 2,082 | 7,369 |
| `internal/appmeta` | 1 | 28 | 0 | 0 | 28 |
| `internal/backend` | 9 | 2,785 | 4 | 811 | 3,596 |
| `internal/backend/apk` | 2 | 707 | 2 | 210 | 917 |
| `internal/backend/apt` | 2 | 1,217 | 2 | 366 | 1,583 |
| `internal/backend/arch` | 3 | 1,620 | 3 | 555 | 2,175 |
| `internal/backend/aur` | 2 | 1,311 | 2 | 566 | 1,877 |
| `internal/backend/dnf` | 2 | 1,151 | 2 | 299 | 1,450 |
| `internal/backend/flatpak` | 2 | 880 | 2 | 250 | 1,130 |
| `internal/backend/snap` | 2 | 590 | 1 | 171 | 761 |
| `internal/backend/zypper` | 2 | 782 | 2 | 221 | 1,003 |
| `internal/cache` | 1 | 175 | 1 | 76 | 251 |
| `internal/cli` | 10 | 5,282 | 2 | 1,542 | 6,824 |
| `internal/config` | 1 | 307 | 1 | 61 | 368 |
| `internal/history` | 4 | 917 | 1 | 147 | 1,064 |
| `internal/netstatus` | 1 | 628 | 1 | 212 | 840 |
| `internal/runner` | 5 | 2,366 | 4 | 995 | 3,361 |
| `internal/search` | 2 | 1,079 | 2 | 759 | 1,838 |
| `internal/ui/components` | 2 | 1,249 | 1 | 158 | 1,407 |
| `internal/ui/modals` | 5 | 1,781 | 1 | 478 | 2,259 |
| `internal/ui/theme` | 1 | 341 | 0 | 0 | 341 |
| `internal/ui/views` | 5 | 774 | 0 | 0 | 774 |

Top 10 largest files: `internal/app/app_test.go` (1,892), `internal/cli/run.go` (1,112), `internal/app/update_tx.go` (1,039), `internal/app/update_keys.go` (1,017), `internal/backend/registry.go` (1,015), `internal/ui/components/widgets.go` (1,000), `internal/app/model.go` (976), `internal/backend/aur/provider.go` (953), `internal/backend/arch/provider.go` (942), `internal/cli/completion_fzf_test.go` (924).

Top churn hotspots (`git log --stat`): `internal/app/update.go` (6,318 lines across 12 commits), `internal/cli/run.go` (2,302 / 6), `internal/app/app_test.go` (2,068 / 12), `internal/backend/registry.go` (1,599 / 5), `internal/app/model.go` (1,440 / 10), `internal/ui/components/widgets.go` (1,274 / 8), `internal/ui/modals/overlays.go` (1,145 / 7), `internal/runner/runner.go` (1,145 / 7).

### Commit history (`git log --oneline | head -50`)

```text
2f290c2 build(release): simplify artifact filenames and ship clean rig binary in archives
31a0e3f test(app): await background runner cleanup before TempDir removal
dbf5e02 build(release): add .zip, .tar.xz, .tar.zst, and native .deb/.rpm/.apk/.pkg.tar.zst formats
bd3ca86 chore!: rename pkgmgr to rig, clean Go project layout, and prepare v1.0.0
d98993c docs: finalize comprehensive user guide, architecture, agent guide, and README
4771676 feat(cli,completions): add --installer flag, fast info preview, and fzf-tab completion
a1cd580 feat(ui,net): add cyber-terminal header network status widget and configurable styles
d38dcc2 pre-netwok-HUD
acfc40b feat!: rename pkgmgr to rig, harden cross-distro backends, and refine TUI/runner
fd0fc9c fix(runner,backend,app,ui): harden non-root sudo/doas/yay auth, advisory locks, and live reload
c8094c4 fix(ui,app): clamp narrow modal borders/height, preserve title corners, and reconcile AUR InstalledSize
e00ca6d fix(cli): reconcile InstalledSize for installed AUR and native packages
64be1ab fix(runner,ui,app): fix Ctrl+C stop, sudo auth prompt, interactive retry, tx summary, and tab cursor reset
58d6f84 feat(cli,completions): add tx summary, fzf picker, __complete, and multi-shell completions
6f5fa6e feat(search): support inline query DSL filters for repo, size, and status
7597dc1 feat(cli): add cross-distro headless CLI, smart source selection, and styled help
c340f75 feat(backend,tui): fix live PreferredRepo sorting and add native ReinstallProvider
9f9b7cc feat(ui,cli): move S col right, always show Description, add source/search flags & docs
16575d4 feat(runner,backend): add detached SUDO_ASKPASS auth, lazy sync, and Arch/helper AUR guards
6168f8a test,docs: add multi-distro Podman/Distrobox suites and Phase 2 documentation
8b1411b feat(ui,runner,cache): add embedded PTY runner, distro-isolated cache, history viewer, and status column polish
8c763b4 feat(backend,history): add Phase 2 distro/source backends and audit recovery
533e9e0 feat(ui): add 4 switchable UI layout variations, scrollbars, and visual polish
df6cc2f fix(ui,runner): fix alphabetical sort, vim keys, beam cursor, detail wrap, and live PTY output
32a0062 test: add teatest v2 snapshots and live Podman archlinux verification
b237916 feat(ui): build 4-tab Bubble Tea v2 TUI with Vim keybinds and terminal theme
fd87b4f feat(arch): implement pacman backend, safety guards, and dual runner
05e9478 feat(core): add cross-distro interfaces, XDG config, cache, history, and sharded fuzzy search
4fbd01f chore: initialize Go module, docs, build scripts, and CI
```

### Build and test results

Command: `export PATH="/home/atomic/.local/share/mise/shims:$PATH" && cd /home/atomic/Projects/rig-rs/.scratch/rig-v1 && ./scripts/build.sh && go vet ./... && go test -race -count=1 ./...`
- Result: exit `0` in **25 s**.
- Binary: `./bin/rig` — **13 MiB**, `ldd` -> `not a dynamic executable`.
- Slowest test packages: `cmd/rig` (15.540 s), `internal/app` (5.493 s), `internal/runner` (3.507 s), `internal/ui/modals` (1.173 s), `internal/backend/aur` (1.151 s).
- Zero test files in: `internal/appmeta`, `internal/ui/theme`, `internal/ui/views`.

### CLI latency & subprocess counts (CachyOS, isolated XDG dirs)

| Command | Elapsed | Subprocesses (`PATH` shim) | Notes |
| --- | ---: | ---: | --- |
| `rig --version` | 2.3 ms | — | exit 0 |
| `rig --backends` | 4.1 ms | — | detected `pacman=true`, `flatpak=true`, `yay`, `paru` |
| `rig search --pacman ripgrep` (cold) | 5,060.3 ms | — | 9 stdout lines |
| `rig search --pacman ripgrep` (shim) | 3,860.3 ms | **26** | `pacman-conf --repo-list` ×4, `pacman -Sl` ×3, `pacman -Q/-Qeq/-Qdq` ×2 each, `flatpak` ×3, `checkupdates` ×3 |
| `rig list --installed --pacman` | 5,690.4 ms | — | 1,408 stdout lines |
| `rig list --installed --pacman` (shim) | 5,808.2 ms | **18** | includes `flatpak list`, `yay -Sl aur --color never`, `pacman-conf --root /` |
| `rig info --pacman ripgrep` | 468.9 ms | — | `tryFastInfo` path |
| `rig __complete remove ''` | 4,673.0 ms | — | 250 stdout lines |
| `rig __complete remove ''` (shim) | 4,833.7 ms | **13** | includes `flatpak list`, 10× `arch.ListInstalled`, `yay -Sl aur --color never` |
| `rig __complete install --pacman rip` | 523.1 ms | — | 3 stdout lines |
| `rig repos list` (shim) | 1,255.1 ms | **5** | `pacman-conf --repo-list`, `pacman -Sl`, `flatpak remotes`, `flatpak remote-ls` ×2 |

Disk cache produced under `.scratch/rig-v1-xdg/cache/rig/`: `catalog-cachyos.gob` (**34 MiB**), `aur-meta.json.gz` (**14.8 MiB** compressed, **130,647 entries**), `aur-meta.etag` (17 B).

### TUI startup, idle CPU, and memory (120×34 PTY, `--dry-run`, warm cache)

Measured after 12 s warmup (sync settled around `last_big=5.6–5.8s`) over two consecutive 5 s windows via `/proc/<pid>/stat` and `/proc/<pid>/status`:

| Mode | First byte | Idle CPU (win 1 / win 2) | Idle PTY reads/s | VmRSS / VmHWM |
| --- | ---: | ---: | ---: | ---: |
| Default (`TERM=xterm-256color`, `COLORTERM=truecolor`, HUD anim ON) | 1,218.7 ms | **9.20% / 11.29%** | 14.2 / 13.7 (1,849 B / 1,785 B) | **1,697.2 MiB / 1,697.2 MiB** |
| `NO_COLOR=1` (HUD anim OFF) | 1,077.7 ms | **0.00% / 0.00%** | 0.0 / 0.0 (0 B / 0 B) | **1,756.3 MiB / 1,756.3 MiB** |

*(Initial cold/first-pass run recorded `first_byte=1,188.7 ms`, `idle_cpu=7.15%`, `rss=881.8 MiB` for default `--pacman`, and `first_byte=1,216.3 ms`, `idle_cpu=0.20%`, `rss=1,706.5 MiB` for `NO_COLOR=1 --pacman`.)*

Startup raw PTY capture saved at [tui-default-startup.raw](file:///home/atomic/Projects/rig-rs/docs/phase-r/captures/tui-default-startup.raw).

### Not measured

- Live package install/upgrade/remove progress redraw FPS and trailing-output drop rate (no `podman`; host mutation forbidden).
- `apt`, `dnf`, `zypper`, `apk`, `snap` runtime latency and subprocess counts (not installed / no `podman`).
- Search keystroke p50/p99 latency inside TUI (not instrumented via PTY key-echo benchmark).
- `pprof` CPU/heap allocation breakdown (not run).

## Worth keeping

- **Canonical `PkgKey = (Backend, Repo, Scope, Name)`** identity (`internal/backend/types.go:34-44`) — prevents collapsing overlapping repos (`omarchy/firefox` vs `extra/firefox`, Flatpak `user` vs `system`).
- **Ignoring `pacman -Sl` `[installed: ...]` hints** and deriving installed/update state strictly from local DB + `checkupdates` (`internal/backend/arch/parsers.go:14-16`).
- **No partial upgrades invariant** (`pacman -S --needed`, never `pacman -Sy <pkg>`, full `-Syu` for updates) (`internal/backend/arch/provider.go:533-566`).
- **Locale-safe subprocess parsing (`LC_ALL=C`, `LANG=C`)** (`internal/backend/helpers.go:30`).
- **Btrfs-aware advisory lock checking via `/proc/self/mountinfo` + `/proc/locks`** (`internal/backend/lock.go:49-172`).
- **Non-destructive config reordering** (preserving comments/whitespace/`[options]`) with SHA-256 backup manifests (`internal/backend/arch/pacmanconf.go`, `internal/history/store.go:365-469`).
- **Crash-safe `active_run.json` journal + `/proc/<pid>` reconciliation** and JSONL audit log (`internal/history/store.go:260-363`).
- **Running kernel + `HoldPkg` protection behind explicit `CONFIRM` prompt** (`internal/backend/arch/provider.go:773-805`, `internal/ui/modals/confirm.go:59-71`).
- **Omarchy `00-omarchy-update-guard.hook` default-safe blocking** with explicit opt-in bypass (`internal/backend/detect.go:142-144`).
- **Distro-keyed cache filenames** (`catalog-<distro>.gob`) so shared `$HOME` / Distrobox setups never collide (`internal/cache/store.go:65-105`).
- **Pre-cleanup of stale pacman `download-*` dirs before `pacman -Scc`** (`internal/backend/arch/provider.go:654-692`).
- **Forgiving live-typing inline search DSL parser** (`internal/search/query.go`) — clean grammar worth porting once unit inconsistency is fixed.
- **Zero-UI-to-shell rule** (`internal/app` and `internal/ui` never call `exec.Command`).
- **`Esc` never quits** convention (`internal/app/update_keys.go:72-93`).

## Open questions

1. Should v2 drop `AUR` full-catalog in-memory preload (130,647 entries) in favor of lazy/on-demand or mmap'd compact cache to keep RSS < 50–100 MiB?
2. Should v2 eliminate the animated network telemetry HUD entirely (given its 9–11% idle CPU cost and non-essential scope), or replace it with a single static/manual connectivity probe?
3. What is the exact credential-passing protocol v2 should adopt for `sudo -A` / `doas` so AUR helpers (`yay`/`paru`) and `PKGBUILD` scripts can never inspect the user's password in env or `/proc`?
4. How should v2 test `apt`, `dnf`, `zypper`, and `apk` backends in this environment given `podman` is currently absent on the host?
5. Should v2 preserve `rig`'s CLI subcommands, inline search DSL, and shell completions in v2.0, or defer them until the core TUI + unified PTY/progress engine is complete?
