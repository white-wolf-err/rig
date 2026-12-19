# Phase R3 Research: Performance, Visual Design, UX, Accessibility, and Color Palettes

> **Date verified:** 2026-12-19
> **Scope:** Primary-source research for `rig` v2 (`ratatui` + `crossterm` Rust TUI). Covers render/event-loop performance, catalog caching, incremental fuzzy matching, TUI visual design & UX patterns, honest progress indicators (`no-fake-data`), accessibility, icon fallback, exact upstream color palettes with programmatically computed WCAG 2.1/2.2 contrast ratios and Machado (2009/2010) color-vision-deficiency (CVD) distances, truecolor → xterm-256 → ANSI-16 degradation, and brief refinements.
> **Note on honesty:** All contrast ratios, luminance values, CVD CIEDE2000 distances, and xterm-256 nearest-color indices in this document were computed via Python scripts against raw upstream palette files fetched on 2026-12-19. No rig v2 runtime benchmarks exist yet; upstream benchmarks are labeled as such.

---

## 1. Performance Engineering for Rust TUIs

### 1.1 Sub-16 ms Input Latency and ~0% Idle CPU (`ratatui` + `crossterm`)

`ratatui` is an **immediate-mode** rendering library with double-buffered diffing: every call to `Terminal::draw()` builds the widget tree into a current `Buffer`, diffs it cell-by-cell against the previous frame's `Buffer`, and emits minimal terminal commands for changed cells ([ratatui Rendering Under the Hood](https://ratatui.rs/concepts/rendering/under-the-hood/); [ratatui `Buffer::diff_iter`](https://github.com/ratatui/ratatui/blob/main/ratatui-core/src/buffer/buffer.rs)).

Because diffing iterates over all `width × height` cells (computing Unicode display widths and comparing symbols/styles), **continuous 60 Hz redraw loops burn CPU even when nothing changes**. To achieve ~0% idle CPU and sub-16 ms input response:

1. **Event-driven loop with no always-on tick timer.**
   - Sync path: block in `crossterm::event::poll(timeout)` ([`event.rs`](https://github.com/crossterm-rs/crossterm/blob/master/src/event.rs)) with `timeout` derived from the *next deadline* (e.g., `None` / long idle wait when no animation or PTY stream is active, or `min(16 ms - elapsed, next_anim_deadline)` when active).
   - Async (`tokio`) path: `select!` over `crossterm::event::EventStream` (behind the `event-stream` feature flag; spawns a background poll thread with a `sync_channel(1)` waker, [`event/stream.rs`](https://github.com/crossterm-rs/crossterm/blob/master/src/event/stream.rs)), a bounded channel of background `Msg`s, and a **conditional** interval timer enabled *only* while an animation (spinner/transition) or live PTY output is active.
   - Note from Ratatui FAQ: `ratatui` itself is synchronous; only event reading (`EventStream`) and background tasks benefit from `async` ([ratatui FAQ](https://ratatui.rs/faq/)). Also filter `key.kind == KeyEventKind::Press` to avoid duplicate press/release events on terminals supporting kitty keyboard protocol or Windows ([ratatui FAQ](https://ratatui.rs/faq/)).
2. **Dirty flag.** Track `state_dirty: bool` returned/set by `update(state, msg)`. Skip `terminal.draw()` entirely when `!state_dirty` and no active animation frame is due.
3. **Input & background-event coalescing.** Drain *all* immediately ready events (`poll(Duration::ZERO)` / `try_recv()` loop) before rendering a single frame. Fast scrolling or PTY bursts collapse into one `draw()` instead of queuing one full render per keystroke or byte.
4. **Frame-rate cap (60 fps = 16.67 ms budget).** Never render more than once per frame interval while streaming PTY output or background search updates; schedule a trailing flush so the final state is never dropped.
5. **Non-blocking UI thread.** Keep catalog parsing, I/O, fuzzy matching, and PTY reading off the UI thread. Publish PTY state as a latest-snapshot handle (`Arc<Mutex<_>>` or `tokio::sync::watch`) rather than sending one message per byte or line.

### 1.2 Fast Catalog Loading: `rkyv` vs `postcard` vs `bincode`

| Crate | Model | Schema Evolution | Validation & Safety | Status / Source |
| :--- | :--- | :--- | :--- | :--- |
| **`rkyv`** | Zero-copy deserialization directly from byte slice / `mmap` via relative pointers | **Not built in.** Changing struct fields changes binary layout; requires manual magic header + schema version enum (or discarding/rebuilding cache on version mismatch) | Safe API `rkyv::access::<ArchivedT, E>(&bytes)` uses `bytecheck` (enabled by default, with `rancor` errors) to verify bounds, alignment, UTF-8/bool validity, and subtree ranges; `access_unchecked` is `unsafe` and must never touch untrusted/corrupted files | Active; [docs.rs/rkyv](https://docs.rs/rkyv/latest/rkyv/), [`rkyv/src/lib.rs`](https://github.com/rkyv/rkyv/blob/master/rkyv/src/lib.rs), [`rkyv/src/api/mod.rs`](https://github.com/rkyv/rkyv/blob/master/rkyv/src/api/mod.rs), [rkyv#164](https://github.com/rkyv/rkyv/issues/164) |
| **`postcard`** | Compact `no_std` Serde binary format (varint integers, length-prefixed slices/strings, enum discriminants) | Not automatic, though `postcard-schema` exists; version header still required for cache invalidation | Safe deserialization (allocates owned structs/strings, or borrows `&str`/`&[u8]` from loaded buffer); documented Wire Spec 1.0 (stable v1.x) and 1.1 (v2.0 RCs) | Active; [docs.rs/postcard](https://docs.rs/postcard/latest/postcard/), [`jamesmunns/postcard`](https://github.com/jamesmunns/postcard) (`v1.2.0` stable; `2.0.0-rc.N` on `main`) |
| **`bincode`** | Serde / custom binary serializer | None | N/A — **do not adopt for new projects** | **UNMAINTAINED** (`RUSTSEC-2025-0141`, 2025-12-16; GitHub repo archived Aug 2025; development permanently ceased). Advisory recommends `wincode`, `postcard`, `bitcode`, or `rkyv` ([RUSTSEC-2025-0141](https://rustsec.org/advisories/RUSTSEC-2025-0141.html), [raw advisory](https://raw.githubusercontent.com/RustSec/advisory-db/main/crates/bincode/RUSTSEC-2025-0141.md)) |

**Critical `rkyv` + `memmap2` tradeoffs for `rig`'s package catalog cache:**
- **Alignment:** `rkyv` requires the buffer's base address to satisfy `align_of::<ArchivedT>()` (e.g., `rkyv::util::AlignedVec` gives 16-byte alignment). OS page-aligned `mmap` satisfies alignment at offset 0, *provided* any magic/version header preceding the archive is padded to a multiple of the root archive alignment (typically 16 bytes) or stored in a fixed aligned header / footer.
- **Format-control features:** `rkyv`'s README/lib docs warn that enabling/disabling non-default format-control feature flags breaks binary compatibility ([`rkyv/src/lib.rs`](https://github.com/rkyv/rkyv/blob/master/rkyv/src/lib.rs)). Pin features explicitly.
- **`memmap2` safety:** Every file-backed constructor (`Mmap::map`, `MmapOptions::map`) is `unsafe` because concurrent truncation or modification of the underlying file (in- or out-of-process) causes **Undefined Behavior / `SIGBUS`** ([`memmap2` `src/lib.rs`](https://github.com/RazrFalcon/memmap2-rs/blob/master/src/lib.rs), [docs.rs/memmap2](https://docs.rs/memmap2/latest/memmap2/)). Mitigation: write new caches to a temp file in the same directory and **atomically `rename(2)`** over the cache path (so readers keep their old inode alive and uncorrupted). Restrict cache directory permissions to `0700` / file `0600`.
- **Recommendation:** For a disposable package-catalog cache (e.g., ~100k packages, rebuildable from pacman/apt/dnf), **a magic header + schema version + `rkyv` (validated with `rkyv::access` + `bytecheck`, never `access_unchecked`)** gives instant cold-start reads without allocating 100k heap `String`s — paired with atomic rename writes so `Mmap::map` cannot observe partial writes. Alternatively, `std::fs::read` into an `AlignedVec` (or `postcard` if cache size is only a few MB) avoids `unsafe` mmap entirely if startup measurements show read+validate is already well under the 100 ms first-frame target. Measure both on real Arch/Debian/Fedora catalogs using `criterion` and [rust_serialization_benchmark](https://github.com/djkoloski/rust_serialization_benchmark) methodology before locking in `unsafe` mmap. **Never use `bincode`.**

### 1.3 Incremental Fuzzy Matching (`nucleo` vs `skim` vs `fuzzy-matcher`)

Primary source: [`helix-editor/nucleo`](https://github.com/helix-editor/nucleo) ([README](https://raw.githubusercontent.com/helix-editor/nucleo/master/README.md), [`src/lib.rs`](https://raw.githubusercontent.com/helix-editor/nucleo/master/src/lib.rs), [`src/worker.rs`](https://raw.githubusercontent.com/helix-editor/nucleo/master/src/worker.rs), [`src/pattern.rs`](https://raw.githubusercontent.com/helix-editor/nucleo/master/src/pattern.rs), [`matcher/src/config.rs`](https://raw.githubusercontent.com/helix-editor/nucleo/master/matcher/src/config.rs), [`matcher/src/pattern.rs`](https://raw.githubusercontent.com/helix-editor/nucleo/master/matcher/src/pattern.rs)), [docs.rs/nucleo](https://docs.rs/nucleo/latest/nucleo/), [docs.rs/nucleo-matcher](https://docs.rs/nucleo-matcher/latest/nucleo_matcher/).

**Architecture of `nucleo`:**
- **`Injector<T>`:** Cloneable, `Send + Sync`, backed by an append-only lock-free/wait-free `boxcar::Vec<T>` (`push` / batched `extend`, preferring `extend` when adding >1k items or from multiple threads). Invokes a user-supplied `notify: Arc<dyn Fn() + Sync + Send>` callback (which is **not debounced** — debounce to 60 Hz in the app or flip an `AtomicBool` / wake the event loop).
- **Worker threadpool:** Built on `rayon::ThreadPool` (`num_threads: Option<usize>`, defaulting to hardware thread count), with one thread-local `nucleo_matcher::Matcher` per worker thread and cooperative cancellation via `AtomicBool`. Uses parallel quicksort (`par_sort::par_quicksort`).
- **`MultiPattern` + incremental append optimization:** `nucleo.pattern.reparse(col, text, CaseMatching::Smart, Normalization::Smart, append)` updates columns; when `append == true` (caller guarantees the previous query is a prefix of the new query and the last atom is not negated), `nucleo` sets `Status::Update` and filters *only the previous match set* instead of rescoring the entire corpus.
- **`tick(timeout_ms)`:** Recommended timeout is `10` ms. Cancels in-flight work if pattern or item set restarted, waits up to `timeout` ms for the running worker to finish, updates the immutable snapshot if complete, and spawns the next pass if new items arrived. Returns `Status { changed: bool, running: bool }`.
- **`Snapshot<T>`:** Immutable, lock-free view for rendering (`snapshot.matched_item_count()`, `snapshot.matched_items(visible_start..visible_end)`). Only materialize rows visible in the viewport.
- **Unicode, normalization & smart-case:** Presegments haystacks once into `Utf32String` graphemes (avoiding char-vs-UTF-8 index mismatches); matches first codepoint of each grapheme; **ASCII fast path** stores bytes instead of `chars` and uses `memchr`-style aggressive prefiltering; falls back to `O(N)` greedy matcher on very long strings to prevent `O(mn)` blowup. `CaseMatching::Smart` (default when `unicode-casefold` feature is enabled) ignores case when all chars in an atom are lowercase and respects case otherwise. `Config::DEFAULT` sets `normalize: true` (Latin script → ASCII) and `ignore_case: true`.
- **Two-matrix Smith-Waterman:** Uses separate matrices (unlike `fzf`'s single matrix) to find globally optimal matches (e.g., matching `foo` in `xf foo` scores `x__foo` rather than `xf_oo`).
- **Caveat on API stability:** Upstream explicitly notes `nucleo-matcher` is stable/feature-complete, whereas the high-level `nucleo` crate may still see minor API changes. Wrap `nucleo` behind a small internal `SearchEngine` adapter.

**Upstream benchmark comparison (all files in the Linux kernel source tree; quoted from [`helix-editor/nucleo` README](https://raw.githubusercontent.com/helix-editor/nucleo/master/README.md)):**

| Pattern | `nucleo` Mean | `skim` (old `fuzzy-matcher` basis) Mean | Speedup |
| :--- | :---: | :---: | :---: |
| `"never_matches"` | 2.30 ms | 17.44 ms | ~7.6× |
| `"copying"` | 2.12 ms | 16.85 ms | ~7.9× |
| `"/doc/kernel"` | 2.59 ms | 18.32 ms | ~7.1× |
| `"//.h"` | 9.53 ms | 35.46 ms | ~3.7× |

*(Note: `fuzzy-matcher` on crates.io is `0.3.7`, last updated `2020-10-04` — effectively unmaintained; `skim` is actively maintained at `5.9.0`, updated `2026-10-27`, and is primarily a standalone interactive finder binary/TUI, whereas `nucleo` / `nucleo-matcher` is purpose-built for embedding into a custom Ratatui UI with non-blocking snapshots and superior Unicode/grapheme handling. Query note: check `crates.io/api/v1/crates/fuzzy-matcher` and `crates.io/api/v1/crates/skim`.)*

### 1.4 Avoiding Redraw Storms, Per-Frame Allocations, and Screen Tearing

1. **Visible-row windowing:** Never construct `Vec<Row>` or `Vec<ListItem>` for 100k packages inside `view()`. Index into `snapshot.matched_items(scroll_offset..(scroll_offset + viewport_height))` — O(viewport height), typically 20–60 rows.
2. **Precomputed display strings:** Format sizes (`"14.2 MiB"`), repo badge labels, version columns, and truncated descriptions *once* when a catalog entry loads (or cache per-width formatted slices), not on every frame. Avoid `format!()` inside per-cell/per-row loops when static `&str` slices work.
3. **`Buffer::diff_iter` awareness:** Ratatui's `Buffer::diff_iter` skips the trailing blank cell after a double-width glyph ([`buffer.rs`](https://github.com/ratatui/ratatui/blob/main/ratatui-core/src/buffer/buffer.rs)), and only writes changed cells. Keep `Clear` widgets scoped strictly to active overlays/modals — don't wipe the whole buffer every frame unnecessarily.
4. **Synchronized output mode (`DEC Private Mode 2026`):**
   - **Wire format:** `BSU` = `CSI ? 2026 h` (`\x1b[?2026h`), `ESU` = `CSI ? 2026 l` (`\x1b[?2026l`). Spec: [Contour VT Extensions: Synchronized Output](https://github.com/contour-terminal/contour/blob/master/docs/vt-extensions/synchronized-output.md).
   - **Feature detection:** Optional `DECRQM` query `CSI ? 2026 $ p`; response `CSI ? 2026 ; <val> $ y` where `1`/`2` = supported, `0`/`4` = unsupported (or no reply).
   - **In `crossterm`:** `BeginSynchronizedUpdate` / `EndSynchronizedUpdate` write `csi!("?2026h")` and `csi!("?2026l")` ([`crossterm/src/terminal.rs`](https://github.com/crossterm-rs/crossterm/blob/master/src/terminal.rs), [docs.rs](https://docs.rs/crossterm/latest/crossterm/terminal/struct.BeginSynchronizedUpdate.html)). **Wrap `terminal.draw(...)` in `queue!(stdout, BeginSynchronizedUpdate)?` ... `execute!(stdout, EndSynchronizedUpdate)?`** and *always* emit `EndSynchronizedUpdate` on panic/exit (terminals apply a safety timeout, typically ~1 s, if `ESU` is lost).
   - **Verified terminal support (checked directly in upstream source/changelogs on 2026-12-19):**
     - **Supported:** **Ghostty** ([`src/terminal/modes.zig:412`](https://github.com/ghostty-org/ghostty/blob/main/src/terminal/modes.zig)), **Alacritty >= 0.13.0** ([`CHANGELOG.md:281`](https://github.com/alacritty/alacritty/blob/master/CHANGELOG.md) — switched from legacy `DCS` to `CSI 2026`), **KDE Konsole** ([`src/Vt102Emulation.cpp:2350-2351`](https://github.com/KDE/konsole/blob/master/src/Vt102Emulation.cpp)), **GNOME VTE** ([`src/vteseq.cc:9798`](https://gitlab.gnome.org/GNOME/vte/-/blob/master/src/vteseq.cc) `Terminal::XDGSYNC`), **foot** ([`csi.c:555,668,717,763`](https://codeberg.org/dnkl/foot/src/branch/master/csi.c)), **Contour**, **Kitty**, **WezTerm**, **iTerm2**, **mintty**, **notcurses** ([Contour spec](https://github.com/contour-terminal/contour/blob/master/docs/vt-extensions/synchronized-output.md)).
     - Note: Older terminals silently ignore unknown private modes `CSI ? 2026 h/l` in most cases, though querying via `DECRQM` with a short timeout at startup avoids even sending it where unsupported. Note also: `tmux` / `screen` passthrough and older Windows Terminal versions vary — verify in real terminal tests before assuming zero flicker over multiplexers.

---

## 2. TUI Visual Design & UX Best Practices

### 2.1 Reference TUIs Studied (Primary Sources)

| Tool | Source | Key Architectural & UX Lessons for `rig` |
| :--- | :--- | :--- |
| **`lazygit`** | [`jesseduffield/lazygit`](https://github.com/jesseduffield/lazygit), [`Keybindings_en.md`](https://raw.githubusercontent.com/jesseduffield/lazygit/master/docs/keybindings/Keybindings_en.md) | **Single-source-of-truth keymap**: keybindings docs are auto-generated from the same definitions that power the `?` keybindings menu. Focused pane uses bright border highlight; `Esc` cancels innermost popup/prompt, `q`/`Ctrl+c` quits; screen-mode cycling (`+`/`_`) expands focused pane. |
| **`k9s`** | [`derailed/k9s`](https://github.com/derailed/k9s), [k9scli.io](https://k9scli.io/) | **Command/filter clarity**: `/` interactive filter (with inverse `!` and `-f` fuzzy modes), `:` resource jump, `?` context-sensitive help overlay showing active shortcuts + custom hotkeys, `Esc` consistently backs out of prompt/filter/view without quitting. Destructive delete (`Ctrl-d`) requires an explicit confirmation modal. |
| **`btop`** | [`aristocratos/btop`](https://github.com/aristocratos/btop) | **High-density data visualization**: selectable graph symbol sets (braille / block / tty fallback) for graceful degradation across fonts, auto-scaling sparkline graphs driven strictly by real sampled telemetry, keyboard-navigable menus with highlighted mnemonic letters and optional mouse click/scroll. |
| **`yazi`** | [`sxyazi/yazi`](https://github.com/sxyazi/yazi), [Why is Yazi Fast?](https://yazi-rs.github.io/blog/why-is-yazi-fast), [Yazi FAQ](https://yazi-rs.github.io/docs/faq/) | **Non-blocking async I/O & task UX**: all I/O async, CPU work spread across threads, preloading for instant previews, dedicated task scheduler UI with real-time progress updates & cancellation. Explicitly documents that Nerd Font icons require user-installed patched fonts (no fake auto-detection). |
| **`helix`** | [`helix-editor/helix`](https://github.com/helix-editor/helix), [keymap docs](https://docs.helix-editor.com/keymap.html) | **Picker ergonomics & built-in themes**: `nucleo`-backed fuzzy picker with live preview pane; cohesive built-in theme definitions including `tokyonight`, `catppuccin_mocha`, `rose_pine`, and `kanagawa`; discoverable key-hint popups for multi-key modes (`Space` menu). |
| **`crush`** | [`charmbracelet/crush`](https://github.com/charmbracelet/crush) | **Modern layered aesthetic**: Bubble Tea + Lip Gloss surface hierarchy (subtle background shifts instead of noisy ASCII boxes everywhere), clear session/status indicators, first-class terminal aesthetics across macOS/Linux. |
| **`glow`** | [`charmbracelet/glow`](https://github.com/charmbracelet/glow) | **Dual CLI + TUI ergonomics**: clean TUI browser paired with a `less`-familiar pager (`?` lists hotkeys); progressive chrome — minimal clutter so content (package descriptions, install logs) dominates the viewport. |

### 2.2 Layout, Information Hierarchy, Density, and Selection

1. **Responsive breakpoints (one layout function, no duplicate screens):**
   - **Wide (`>= 120` cols):** Persistent horizontal split — package list (~55–60%) + detail/preview pane (~40–45%). Always-visible search bar at top; context-sensitive key-hint footer (1 row) at bottom.
   - **Medium (`80..119` cols):** Full-width package list; detail pane toggles as a focused drawer/overlay (`Enter`/`Space`/`Tab` or `d`) so table columns remain readable without cramping.
   - **Narrow (`< 80` cols):** Single-column layout, compact row format (name + status icon + short repo tag, hiding secondary columns like install size/build date until detail view).
2. **Surface layering over heavy borders:** Prefer 3 subtle luminance tiers (`surface` for headers/status/modals, `bg` for main content, `surface_alt` for alternating stripes, hovered/active rows, or inline pills) paired with thin rounded or plain box borders (`border` low-contrast decorative, `border_focus` high-contrast >= 3:1). Avoid double-boxed nested borders inside panes ("box soup").
3. **Full-row selection:** Highlight the entire row width (`Rect` fill with `selection_bg`, crisp `selection_fg` >= 4.5:1) rather than only coloring the package name. Ensure every status/badge color rendered *inside* the selected row still clears 4.5:1 against `selection_bg` (see Section 3 — Tokyo Night `blue0 #3d59a1` fails this!). When `NO_COLOR` is active, mark selection with `Modifier::REVERSED` ([ratatui Choosing Colors](https://ratatui.rs/recipes/render/choose-colors/)).
4. **Repo-badge styling:** Use compact fixed-width or padded uppercase/lowercase pills (`[core]`, `[extra]`, `[aur]`, `[apt]`, `[dnf]`) using **either**:
   - *Tinted text on `bg`/`surface`* (lightweight, high density; verify >= 4.5:1 vs `bg`, `surface`, and `selection_bg`), **or**
   - *Filled accent pill with dark `surface` foreground* (stronger scannability; verified >= 5.27:1 across all 6 adjusted palettes in Section 3.4).

### 2.3 Keybinding Conventions & Discoverability

- **Vim-first + arrows:** `j`/`k` and `↓`/`↑` move selection; `Ctrl+d`/`Ctrl+u` and `PgDn`/`PgUp` page; `g`/`G` and `Home`/`End` jump; `h`/`l` or `←`/`→` or `Tab`/`Shift+Tab` switch panes/tabs. `/` focuses search (always visible at top, never hidden).
- **`Esc` semantics:** Always exits/dismisses the *innermost* transient layer (confirmation modal → help overlay → detail overlay → active search/filter input → clears multi-selection) and **never quits the app**. Quit uses `q` (only at top level, never when typing in search) and `Ctrl+c` (cleanly restores terminal; if a transaction is running, prompts cancel/confirm rather than leaving dpkg/pacman DB locked).
- **Single-source-of-truth keymap:** Define every binding once as structured metadata `(context, key_combo, action, short_label, description, show_in_footer)`. Derive (a) input dispatch, (b) the context-sensitive 1-line footer hint bar (showing the 5–7 most relevant actions for the current focus), (c) the `?` help overlay, and (d) snapshot/doc generation from this single table — following `lazygit`'s pattern.

### 2.4 Progress & Loading Patterns (`no-fake-data` Compliant)

Every visual indicator must map to an **exact observed input** (per `.agents/skills/no-fake-data/SKILL.md`):

| Pattern | When to Use | Exact Glyphs / Behavior |
| :--- | :--- | :--- |
| **Sub-cell horizontal progress bar** | Real `bytes_done / bytes_total` or `completed / total` observed (e.g., `apt` `dlstatus:`/`pmstatus:`, `libalpm` callbacks, known step count) | `▏▎▍▌▋▊▉█` (U+258F..U+2588, 1/8-cell resolution, 8× smoother than whole-block bars). Clamped to `[0, total]`, monotonic within a step; **never advances without new observed bytes/items**. |
| **Indeterminate spinner** | Process is running with *no* numeric progress signal (e.g., `pacman` hook/scriptlet, metadata refresh without Content-Length, lock wait) | Distinct from bars so it is never mistaken for a fraction: braille frames (`⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏`) in Unicode, `| / - \` in ASCII, static `[busy]` / `working...` under `reduced_motion`. Pair with real elapsed wall-clock time (`12s`) and live PTY tail. |
| **Phase stepper** | Multi-stage transaction (e.g., `1. Sync → 2. Download → 3. Verify → 4. Install → 5. Hooks`) | Completed step marked **only** when observed complete (`✓ done`); active step shows real bar or spinner; future steps stay `○ pending`. |
| **ETA & speed readout** | Only after real throughput samples exist | Show `unknown` or omit during initial ramp-up or when backend gives no byte rate. Never invent an easing curve or extrapolate past the last observation. |
| **Throughput sparkline** | Rolling window of *real* sampled bytes/sec (e.g., 1 s buckets) | Ratatui vertical bar set `▁▂▃▄▅▆▇█` (U+2581..U+2588; [`ratatui-core/src/symbols/bar.rs`](https://github.com/ratatui/ratatui/blob/main/ratatui-core/src/symbols/bar.rs)), rendered empty/flat if no samples arrived. Never seed with synthetic baseline waves. |

### 2.5 Error Presentation, Empty States, and Confirmations

- **Errors (never a bare exit code):** Structure every error panel/banner with 4 fields: (1) *What failed* (command/phase & exit status or signal), (2) *Root cause* (parsed if recognized, e.g., `/var/lib/pacman/db.lck` held, DNS failure, disk full, keyring mismatch), (3) *Last relevant output lines* (preserved from PTY scrollback, ANSI-safe), and (4) *Actionable next step* (e.g., `Press r to retry`, `Check running pacman process before removing lock`, `Press o to open full log`).
- **Empty states:** Distinguish (a) *loading / catalog not yet synced* (spinner + real phase), (b) *no matches for query* (show query + suggestion to broaden or press `Esc` to clear), (c) *zero updates available* (explicit `✓ All N installed packages are up to date` with real timestamp of last sync).
- **Confirmation patterns:**
  - Standard install/remove/upgrade: summary modal listing exact package count, additions/removals/upgrades, download/disk delta (if known; else `unknown`), `[y/Enter]` confirm, `[n/Esc]` cancel (default focus on *Cancel* for destructive operations).
  - **Protected packages** (kernel, bootloader, `glibc`, `systemd`, package manager itself, base meta-packages): require typing literal `CONFIRM` (case-sensitive, matching disabled until exact string matches) before enabling the proceed action, with a red warning header naming *which* protected packages are affected.

### 2.6 Accessibility Standards

1. **WCAG 2.1 / 2.2 Success Criteria (primary specs):**
   - **SC 1.4.1 Use of Color (Level A):** Color must never be the sole means of conveying status or meaning ([WCAG 2.1 #use-of-color](https://www.w3.org/TR/WCAG21/#use-of-color)). Pair every status with **icon + short label + color** (e.g., `✓ installed`, `↑ upgradable`, `▲ warning`, `✗ failed`, `● locked`).
   - **SC 1.4.3 Contrast (Minimum) (Level AA):** **4.5:1** for normal text; **3:1** for large text (not generally applicable in fixed-size terminal grids, so target **4.5:1** for *all* readable text roles) ([WCAG 2.1 #contrast-minimum](https://www.w3.org/TR/WCAG21/#contrast-minimum), [WCAG 2.2 #contrast-minimum](https://www.w3.org/TR/WCAG22/#contrast-minimum)).
     - *Exact luminance formula:* WCAG 2.1/2.2 (updated May 2021 from `0.03928`) defines `R = RsRGB / 12.92` if `RsRGB <= 0.04045`, else `((RsRGB + 0.055) / 1.055)^2.4`; `L = 0.2126*R + 0.7152*G + 0.0722*B`; `ratio = (L_lighter + 0.05) / (L_darker + 0.05)` ([WCAG 2.1](https://www.w3.org/TR/WCAG21/)).
   - **SC 1.4.11 Non-text Contrast (Level AA):** **3:1** for active UI component boundaries (focused borders, input boxes, progress bar track vs fill) and meaningful graphical elements ([WCAG 2.1 #non-text-contrast](https://www.w3.org/TR/WCAG21/#non-text-contrast)). Subtle decorative grid dividers do not strictly require 3:1 when layout/focus remains unmistakable, though hitting 3:1 for active/interactive borders is mandatory.
   - **SC 2.3.3 Animation from Interactions (Level AAA):** Provide a toggle to disable non-essential motion ([WCAG 2.1 #animation-from-interactions](https://www.w3.org/TR/WCAG21/#animation-from-interactions)).
2. **`NO_COLOR` & `CLICOLOR` / `CLICOLOR_FORCE`:**
   - **`NO_COLOR`** ([no-color.org](https://no-color.org/)): if present and non-empty (`!val.is_empty()`), suppress ANSI color escape codes by default. Empty string `NO_COLOR=""` is treated as unset. Explicit CLI flag (`--color=always`) or user config overrides `NO_COLOR`.
   - **`CLICOLOR` / `CLICOLOR_FORCE`** ([bixense.com/clicolors](https://bixense.com/clicolors/)): `CLICOLOR=0` disables color; non-zero enables color *only* on a TTY. `CLICOLOR_FORCE` (non-empty and `!= "0"`) forces color even when piped.
   - Recommended precedence (highest → lowest, matching `anstyle-query` / ecosystem practice; [`anstyle-query/src/lib.rs`](https://github.com/rust-cli/anstyle/blob/main/crates/anstyle-query/src/lib.rs)):
     1. Explicit CLI flag (`--color=always|auto|never`)
     2. Explicit config setting
     3. `CLICOLOR_FORCE` (non-empty, `!= "0"`) → enable color
     4. `NO_COLOR` (non-empty) → disable color (`Modifier::REVERSED` / `BOLD` / `UNDERLINED` remain for legibility)
     5. `TERM=dumb` or unset `TERM` (Unix) → disable color
     6. `CLICOLOR=0` → disable color
     7. Auto-detect depth (`COLORTERM`, `TERM`).
3. **`reduced_motion` / `NO_MOTION`:**
   - **There is no ratified POSIX or universal cross-terminal standard for `NO_MOTION` or `REDUCED_MOTION`.** Check config (`reduced_motion = true`), CLI flag (`--reduced-motion`), and honor `NO_MOTION` / `REDUCED_MOTION` (non-empty and not `"0"`/`"false"`) plus `TERM=dumb` as pragmatic opt-outs. Under `reduced_motion`, replace spinning frames with static `[working]`/`[busy]` text, disable `tachyonfx` transitions, and still update real progress bars/logs immediately on observed input.
4. **Color-blind-safe status pairing:**
   - Reference benchmark: **Okabe-Ito** palette (Masataka Okabe & Kei Ito, [jfly.uni-koeln.de/color](https://jfly.uni-koeln.de/color/), popularized by Bang Wong, *Nature Methods* 2011, [nmeth.1618](https://www.nature.com/articles/nmeth.1618)): Orange `#e69f00`, Sky Blue `#56b4e9`, Bluish Green `#009e73`, Yellow `#f0e442`, Blue `#0072b2`, Vermilion `#d55e00`, Reddish Purple `#cc79a7`.
   - Quantitative CVD simulation results in Section 3.5 confirm that standard theme red/green/yellow pairs **collapse under deuteranopia/protanopia** (`ΔE₀₀` as low as `0.9` in Tokyo Night!), proving both (a) icon + label redundancy is mandatory, and (b) shifting `success` toward teal/bluish-green dramatically improves separation.

### 2.7 Nerd Font vs Unicode vs ASCII Icon Fallback

- **Why reliable Nerd Font auto-detection is impossible:** Terminal applications write bytes over a PTY and have no universal protocol to inspect the client font engine, fallback font chain (e.g., JetBrains Mono + Symbols Nerd Font fallback), or remote SSH client font. Non-standard OSC queries fail across multiplexers (`tmux`), SSH, Linux VTs, and most emulators.
- **What well-regarded tools do:**
  - **Starship** ships explicit presets (`nerd-font-symbols` vs [`no-nerd-font`](https://starship.rs/presets/no-nerd-font)) rather than guessing.
  - **Yazi** assumes configured fonts and explicitly documents in its [FAQ](https://yazi-rs.github.io/docs/faq/) that missing Nerd Fonts produce tofu boxes (`□`) requiring user font setup.
  - **`eza`** exposes `--icons=auto|always|never` without probing terminal glyph tables.
- **Recommended `rig` strategy (conservative by default):**
  - Provide 3 explicit icon sets (`ascii`, `unicode`, `nerd`) configurable in `config.toml` and CLI flag `--icons`.
  - Conservative auto-detect when `icons = "auto"`:
    - `TERM=linux` or `TERM=dumb` or non-UTF-8 `LC_ALL`/`LANG` → **`ascii`** (`+`, `^`, `!`, `x`, `*`, `[===--]`).
    - UTF-8 locale on modern terminals (`TERM_PROGRAM`/`KITTY_WINDOW_ID`/`GHOSTTY_RESOURCES_DIR`/`WEZTERM_EXECUTABLE`) → **`unicode`** (`✓`, `↑`, `▲`, `✗`, `●`, `▏▎▍▌▋▊▉█`, `⠋⠙…`).
    - **`nerd` is opt-in** (never guessed silently as default, to avoid shipping tofu boxes over SSH or fresh installs), unless the user explicitly enables it or sets a documented env var such as `RIG_ICONS=nerd`.

---

## 3. Verified Official Color Palettes & Contrast Audit

### 3.1 Upstream Sources (Fetched Raw 2026-12-19)

| Palette | Exact Variant | Primary Upstream Source |
| :--- | :--- | :--- |
| **Tokyo Night** | **Night** (recommended default; darker bg `#1a1b26` gives stronger contrast than Storm `#24283b`) + **Storm** noted | [`folke/tokyonight.nvim` `colors/night.lua`](https://raw.githubusercontent.com/folke/tokyonight.nvim/main/lua/tokyonight/colors/night.lua), [`colors/storm.lua`](https://raw.githubusercontent.com/folke/tokyonight.nvim/main/lua/tokyonight/colors/storm.lua), [`colors/init.lua`](https://raw.githubusercontent.com/folke/tokyonight.nvim/main/lua/tokyonight/colors/init.lua); original [`enkia/tokyo-night-vscode-theme`](https://github.com/enkia/tokyo-night-vscode-theme) |
| **Catppuccin Mocha** | **Mocha** (`palette.json` v1.8.0) | [`catppuccin/palette` `palette.json`](https://raw.githubusercontent.com/catppuccin/palette/main/palette.json), [`catppuccin/catppuccin` `style-guide.md`](https://raw.githubusercontent.com/catppuccin/catppuccin/main/docs/style-guide.md) |
| **Gruvbox Dark** | **Medium** (upstream default `g:gruvbox_contrast_dark='medium'`, `dark0 #282828`) + Hard/Soft comparison | [`morhetz/gruvbox` `colors/gruvbox.vim`](https://raw.githubusercontent.com/morhetz/gruvbox/master/colors/gruvbox.vim), [`ellisonleao/gruvbox.nvim`](https://raw.githubusercontent.com/ellisonleao/gruvbox.nvim/main/lua/gruvbox.lua) |
| **Nord** | **Nord** (Polar Night / Snow Storm / Frost / Aurora) | [`nordtheme/nord` `src/nord.css`](https://raw.githubusercontent.com/nordtheme/nord/develop/src/nord.css) |
| **Rosé Pine** | **main** | [`rose-pine/palette` `palette.json`](https://raw.githubusercontent.com/rose-pine/palette/main/palette.json) |
| **Kanagawa** | **Wave** | [`rebelot/kanagawa.nvim` `lua/kanagawa/colors.lua`](https://raw.githubusercontent.com/rebelot/kanagawa.nvim/master/lua/kanagawa/colors.lua), [`lua/kanagawa/themes.lua`](https://raw.githubusercontent.com/rebelot/kanagawa.nvim/master/lua/kanagawa/themes.lua) |

*(Note: Gruvbox Dark hard vs medium vs soft comparison — `text #ebdbb2` / `gray_245 #928374` / `light4 #a89984` / `bright_red #fb4934` contrast against `bg`: **hard** `#1d2021` = 11.95 / 4.47 / 5.90 / 4.77; **medium** `#282828` = 10.75 / 4.02 / 5.30 / 4.29; **soft** `#32302f` = 9.57 / 3.58 / 4.72 / 3.82. Switching default to `dark0_hard` lifts `bright_red` above 4.5:1 on `bg` without modifying the hex, though it still falls below 4.5:1 on `dark1 #3c3836`.)*

### 3.2 Initial Official Role Mapping — Raw Upstream Audit (Flags Failures)

> **Thresholds:** WCAG 2.1/2.2 **4.5:1** for text roles (`text`, `text_muted`, `accent`, `accent_alt`, `success`, `warning`, `danger`, `info`, `selection_fg`, `repo_*`); **3.0:1** for non-text UI boundaries (`border_focus`, active `border`). Computed with threshold `0.04045`.

#### Surface Luminance Hierarchy

| Palette | `surface` (Hex / `L`) | `bg` (Hex / `L`) | `surface_alt` (Hex / `L`) |
| :--- | :---: | :---: | :---: |
| Tokyo Night (Night) | `#16161e` / 0.0084 | `#1a1b26` / 0.0114 | `#292e42` / 0.0282 |
| Tokyo Night (Storm) | `#1f2335` / 0.0175 | `#24283b` / 0.0221 | `#292e42` / 0.0282 |
| Catppuccin Mocha | `#181825` / 0.0098 | `#1e1e2e` / 0.0140 | `#313244` / 0.0335 |
| Gruvbox Dark (medium) | `#1d2021` / 0.0140 | `#282828` / 0.0212 | `#3c3836` / 0.0406 |
| Nord | `#3b4252` / 0.0544 | `#2e3440` / 0.0341 | `#434c5e` / 0.0717 |
| Rosé Pine (main) | `#1f1d2e` / 0.0137 | `#191724` / 0.0095 | `#26233a` / 0.0192 |
| Kanagawa (Wave) | `#181820` / 0.0095 | `#1f1f28` / 0.0142 | `#2a2a37` / 0.0242 |

*(Note: Nord and Rosé Pine have `surface` lighter than `bg`, matching their upstream specs — `--nord1` status bar over `--nord0`, `surface #1f1d2e` over `base #191724` — whereas Tokyo Night, Catppuccin, Gruvbox, and Kanagawa make chrome/sidebar `surface` darker than main `bg`.)*

#### Raw Upstream Token Failures (Before Adjustment)

| Palette | Failing Official Token | Role | vs `bg` | vs `surface` | vs `selection_bg` (naive) | Root Issue |
| :--- | :--- | :--- | :---: | :---: | :---: | :--- |
| **Tokyo Night (Night)** | `comment #565f89` | `text_muted` | **2.76** ✗ | **2.91** ✗ | **1.08** (`#3d59a1`) ✗ | Fails AA badly (even `dark5 #737aa2` is 4.10 vs `bg`!) |
| **Tokyo Night (Night)** | `blue0 #3d59a1` | `selection_bg` | — | — | `fg #c0caf5` = **4.14** ✗; `danger` = **2.53** ✗; `accent` = **2.65** ✗ | Every single fg role fails AA 4.5:1 on `blue0`! Use `bg_highlight #292e42` instead. |
| **Tokyo Night (Night)** | `fg_gutter #3b4261` | `border` | **1.74** ✗ | **1.83** ✗ | — | Fails SC 1.4.11 (3:1) if used as active UI boundary (fine only for decorative dividers). |
| **Tokyo Night (Storm)** | `comment #565f89` | `text_muted` | **2.35** ✗ | **2.51** ✗ | — | Worse than Night due to lighter `bg #24283b`; `dark5 #737aa2` is 3.49 ✗. |
| **Tokyo Night (Storm)** | `bg_visual` (`#2e3c64`) | `selection_bg` | — | — | `accent` = **4.28** ✗; `danger` = **4.08** ✗ | Use `bg_highlight #292e42` (all pass >= 5.08:1!). |
| **Catppuccin Mocha** | `overlay0 #6c7086` | `text_muted` | **3.36** ✗ | **3.59** ✗ | **1.87** (`#45475a`) ✗ | Even `overlay1 #7f849c` is **4.44** on `base` (misses by 0.06!). Use `overlay2 #9399b2` (5.81 / 6.22; 4.45 on `surface0`) or `subtext0 #a6adc8` (7.37 / 7.89 / 5.65 on `surface0`). |
| **Catppuccin Mocha** | `surface1 #45475a` | `border` | **1.80** ✗ | **1.92** ✗ | — | Fails 3:1; official `overlay0 #6c7086` passes (3.36 / 3.59). |
| **Catppuccin Mocha** | `surface1 #45475a` | `selection_bg` | — | — | `danger #f38ba8` = **3.94** ✗; `accent` = **4.33** ✗ | Switching `selection_bg` to `surface0 #313244` keeps *every* text/status role >= 5.43:1! |
| **Gruvbox Dark (medium)** | `gray_245 #928374` | `text_muted` | **4.02** ✗ | 4.47 ✗ | — | Fails AA; use official `light4 #a89984` (5.30 / 5.90; 4.17 on `dark1`). |
| **Gruvbox Dark (medium)** | `bright_red #fb4934` | `danger` | **4.29** ✗ | 4.77 ✓ | **2.56** (`dark2`) / **3.37** (`dark1`) ✗ | Fails on medium `bg` and `selection_bg`; needs lightness bump (`#fc7b6b`, 5.75 / 6.39 / 4.52). |
| **Gruvbox Dark (medium)** | `dark2 #504945` | `border` | **1.67** ✗ | **1.86** ✗ | — | Official `gray_245 #928374` passes 3:1 (4.02 / 4.47 / 3.16). |
| **Nord** | `nord3 #4c566a` | `text_muted` & `border` | **1.69** ✗ | **1.36** ✗ | **1.17** (`nord2`) ✗ | Severely low contrast; no official Nord neutral between `nord3` and `nord4`. |
| **Nord** | `nord11 #bf616a` | `danger` | **3.05** ✗ | **2.46** ✗ | **2.11** ✗ | Cannot meet AA on *any* Polar Night background without lightness bump. |
| **Nord** | `nord15 #b48ead` / `nord12 #d08770` / `nord9 #81a1c1` | `accent_alt` / `repo_multilib` / `info` | **4.41** / **4.39** / 4.64 | **3.55** / **3.54** / **3.74** ✗ | **3.05** / **3.03** / **3.21** ✗ | Nord's Aurora/Frost hues are too dim against `nord1`/`nord2` for AA text. |
| **Rosé Pine (main)** | `muted #6e6a86` | `text_muted` | **3.42** ✗ | **3.20** ✗ | **2.94** (`overlay`) ✗ | Use official `subtle #908caa` (5.48 / 5.12 / 4.71). (`muted` *passes* 3:1 as `border` on `base`/`surface`.) |
| **Rosé Pine (main)** | `pine #31748f` | `info` / `repo_core` | **3.38** ✗ | **3.16** ✗ | **2.91** ✗ | Too dark for text on dark surfaces; bump to `#3f96b8` (+10.9% L) for 5.27 / 4.92 / 4.53. |
| **Kanagawa (Wave)** | `fujiGray #727169` | `text_muted` | **3.33** ✗ | **3.60** ✗ | **2.64** (`waveBlue1`) ✗ | Even `katanaGray #717c7c` is 3.80 ✗; bump to `#7d8989` (+4.8% L) for 4.52 / 4.88. |
| **Kanagawa (Wave)** | `samuraiRed #e82424` | `danger` | **3.66** ✗ | **3.96** ✗ | **2.91** ✗ | Official `waveRed #e46876` (5.09 / 5.49 / 4.04) and `peachRed #ff5d62` (5.44 / 5.88 / 4.32) pass `bg`/`surface` but just miss on `waveBlue1`. |
| **Kanagawa (Wave)** | `dragonBlue #658594` | `info` | **4.15** ✗ | **4.48** ✗ | **3.29** ✗ | Official `springBlue #7fb4ca` passes everywhere (**7.23 / 7.80 / 5.73**)! |
| **Kanagawa (Wave)** | `sumiInk6 #54546d` | `border` | **2.23** ✗ | **2.41** ✗ | — | Fails 3:1; bump to `#676785` (+8.4% L) for 3.00 / 3.24. |

*(Note: Tokyo Night's computed `bg_visual` from `init.lua:57` — `blend(blue0, bg, 0.4)` — is `#283457` on Night [where all roles pass >= 4.62:1] and `#2e3c64` on Storm [where `accent` 4.28 and `danger` 4.08 fail]. Using official `bg_highlight #292e42` passes **every** role >= 5.08:1 on both Night and Storm.)*

### 3.3 Final WCAG-Compliant Semantic Role Tables (All 6 Palettes + Storm)

> Legend: **bold†** = minimal HSL lightness adjustment (preserving hue & saturation) or documented upstream-palette swap to satisfy WCAG AA (4.5:1 text / 3.0:1 active UI border). `border` (decorative) keeps official token; `border_ui` is the >= 3.0:1 alternative for active interactive control boundaries (inputs, checkboxes, tracks). `text_muted` is required >= 4.5:1 on `bg` and `surface`; selected rows render muted metadata with `selection_fg` or brightened text.

#### 1. Tokyo Night (Night) — **Recommended Default**
`bg #1a1b26` · `surface #16161e` · `surface_alt #292e42` · `selection_bg #292e42` *(swapped from `blue0 #3d59a1`)*

| Role | Token / Fix | Hex | vs `bg` | vs `surface` | vs `sel` |
| :--- | :--- | :---: | :---: | :---: | :---: |
| `text` | `fg` | `#c0caf5` | 10.59 | 11.14 | 8.32 |
| `text_muted` | **`dark5` +2.5%L†** *(or official `fg_dark #a9b1d6` at 8.10)* | **`#7b81a7`** | **4.51** | **4.74** | 3.54 |
| `accent` | `blue` | `#7aa2f7` | 6.79 | 7.14 | 5.33 |
| `accent_alt` | `magenta` | `#bb9af7` | 7.39 | 7.77 | 5.81 |
| `success` | **`green1`†** *(swapped from `green #9ece6a` for CVD — see §3.5)* | **`#73daca`** | **10.26** | **10.80** | **8.06** |
| `warning` | `yellow` | `#e0af68` | 8.55 | 8.99 | 6.72 |
| `danger` | `red` | `#f7768e` | 6.46 | 6.80 | 5.08 |
| `info` | `cyan` | `#7dcfff` | 9.96 | 10.48 | 7.83 |
| `selection_fg` | `fg` | `#c0caf5` | 10.59 | 11.14 | **8.32** |
| `border` (deco) | `fg_gutter` | `#3b4261` | 1.74 | 1.83 | 1.37 |
| `border_ui` (≥3:1) | **`fg_gutter` +16.0%L†** *(or official `dark5 #737aa2` at 4.10)* | **`#5a6594`** | **3.03** | **3.19** | 2.38 |
| `border_focus` | `blue` | `#7aa2f7` | **6.79** | **7.14** | **5.33** |
| `repo_core` | `blue` | `#7aa2f7` | 6.79 | 7.14 | 5.33 |
| `repo_extra` | `green` | `#9ece6a` | 9.35 | 9.84 | 7.35 |
| `repo_multilib` | `orange` | `#ff9e64` | 8.40 | 8.84 | 6.60 |
| `repo_aur` | `magenta` | `#bb9af7` | 7.39 | 7.77 | 5.81 |
| `repo_thirdparty` | `cyan` | `#7dcfff` | 9.96 | 10.48 | 7.83 |

*(Tokyo Night **Storm** variant: `bg #24283b`, `surface #1f2335`, `surface_alt #292e42`, `selection_bg #292e42`; requires **`text_muted = #888eb0`** [`dark5` +6.7%L: 4.54 / 4.85] and **`border_ui = #646fa1`** [`fg_gutter` +20.5%L: 3.00 / 3.21]. All other roles pass identically with `bg`/`surface` ratios: `text` 9.02/9.63, `accent` 5.78/6.18, `accent_alt` 6.30/6.72, `success` 8.75/9.34, `warning` 7.28/7.78, `danger` 5.51/5.88, `info` 8.49/9.07.)*

#### 2. Catppuccin Mocha
`bg #1e1e2e` · `surface #181825` · `surface_alt #313244` · `selection_bg #313244` *(swapped from `surface1 #45475a`)*

| Role | Token / Fix | Hex | vs `bg` | vs `surface` | vs `sel` |
| :--- | :--- | :---: | :---: | :---: | :---: |
| `text` | `text` | `#cdd6f4` | 11.34 | 12.14 | 8.69 |
| `text_muted` | **`overlay2`†** *(swapped from `overlay0 #6c7086`)* | **`#9399b2`** | **5.81** | **6.22** | 4.45 |
| `accent` | `blue` | `#89b4fa` | 7.79 | 8.34 | 5.97 |
| `accent_alt` | `mauve` | `#cba6f7` | 8.07 | 8.64 | 6.19 |
| `success` | **`teal`†** *(swapped from `green #a6e3a1` for CVD — see §3.5)* | **`#94e2d5`** | **11.01** | **11.79** | **8.44** |
| `warning` | `yellow` | `#f9e2af` | 12.91 | 13.81 | 9.89 |
| `danger` | `red` | `#f38ba8` | 7.08 | 7.58 | 5.43 |
| `info` | **`blue`†** *(paired with `teal` for tritanopia ΔE₀₀=10.2)* | **`#89b4fa`** | **7.79** | **8.34** | **5.97** |
| `selection_fg` | `text` | `#cdd6f4` | 11.34 | 12.14 | **8.69** |
| `border` (deco) | `surface1` | `#45475a` | 1.80 | 1.92 | 1.38 |
| `border_ui` (≥3:1) | **`overlay0`†** | **`#6c7086`** | **3.36** | **3.59** | 2.57 |
| `border_focus` | `lavender` | `#b4befe` | **9.17** | **9.81** | **7.03** |
| `repo_core` | `blue` | `#89b4fa` | 7.79 | 8.34 | 5.97 |
| `repo_extra` | `green` | `#a6e3a1` | 11.03 | 11.81 | 8.46 |
| `repo_multilib` | `peach` | `#fab387` | 9.27 | 9.92 | 7.10 |
| `repo_aur` | `mauve` | `#cba6f7` | 8.07 | 8.64 | 6.19 |
| `repo_thirdparty` | `sky` | `#89dceb` | 10.54 | 11.29 | 8.08 |

#### 3. Gruvbox Dark (medium)
`bg #282828` (`dark0`) · `surface #1d2021` (`dark0_hard`) · `surface_alt #3c3836` (`dark1`) · `selection_bg #3c3836` (`dark1`)

| Role | Token / Fix | Hex | vs `bg` | vs `surface` | vs `sel` |
| :--- | :--- | :---: | :---: | :---: | :---: |
| `text` | `light1` | `#ebdbb2` | 10.75 | 11.95 | 8.45 |
| `text_muted` | **`light4`†** *(swapped from `gray_245 #928374`)* | **`#a89984`** | **5.30** | **5.90** | 4.17 |
| `accent` | **`bright_blue` +1.6%L†** *(orig `#83a598` was 4.31 on `sel`)* | **`#88a99c`** | **5.76** | **6.40** | **4.53** |
| `accent_alt` | **`bright_purple` +1.8%L†** *(orig `#d3869b` was 4.23 on `sel`)* | **`#d58da1`** | **5.72** | **6.37** | **4.50** |
| `success` | `bright_green` | `#b8bb26` | 7.14 | 7.94 | 5.62 |
| `warning` | `bright_yellow` | `#fabd2f` | 8.69 | 9.67 | 6.84 |
| `danger` | **`bright_red` +11.0%L†** *(orig `#fb4934` was 4.29 `bg` / 3.37 `sel`)* | **`#fc7b6b`** | **5.75** | **6.39** | **4.52** |
| `info` | `bright_aqua` | `#8ec07c` | 7.01 | 7.79 | 5.51 |
| `selection_fg` | `light0` | `#fbf1c7` | 12.99 | 14.45 | **10.22** |
| `border` (deco) | `dark2` | `#504945` | 1.67 | 1.86 | 1.31 |
| `border_ui` (≥3:1) | **`gray_245`†** | **`#928374`** | **4.02** | **4.47** | **3.16** |
| `border_focus` | `bright_yellow` | `#fabd2f` | **8.69** | **9.67** | **6.84** |
| `repo_core` | `bright_blue` +1.6%L† | `#88a99c` | 5.76 | 6.40 | 4.53 |
| `repo_extra` | `bright_green` | `#b8bb26` | 7.14 | 7.94 | 5.62 |
| `repo_multilib` | `bright_orange` | `#fe8019` | 5.84 | 6.49 | 4.59 |
| `repo_aur` | `bright_purple` +1.8%L† | `#d58da1` | 5.72 | 6.37 | 4.50 |
| `repo_thirdparty` | `bright_aqua` | `#8ec07c` | 7.01 | 7.79 | 5.51 |

#### 4. Nord
`bg #2e3440` (`nord0`) · `surface #3b4252` (`nord1`) · `surface_alt #434c5e` (`nord2`) · `selection_bg #434c5e` (`nord2`)

> Nord has the **most WCAG failures** of all 6 palettes because `nord1`/`nord2` are mid-dark slate grays (`L = 0.054 / 0.072`) while Frost/Aurora accents stay desaturated and muted. Every adjustment below is the minimum HSL lightness bump keeping Nord's exact hues.

| Role | Token / Fix | Hex | vs `bg` | vs `surface` | vs `sel` |
| :--- | :--- | :---: | :---: | :---: | :---: |
| `text` | `nord4` | `#d8dee9` | 9.25 | 7.45 | 6.39 |
| `text_muted` | **`nord3` +34.0%L†** *(orig `#4c566a` was 1.69 / 1.36)* | **`#a5aebe`** | **5.59** | **4.50** | 3.86 |
| `accent` | **`nord8` +1.8%L†** *(orig `#88c0d0` was 4.31 on `sel`)* | **`#8fc4d3`** | **6.54** | **5.27** | **4.52** |
| `accent_alt` | **`nord15` +12.2%L†** *(orig `#b48ead` was 4.41 / 3.55 / 3.05)* | **`#cdb4c8`** | **6.52** | **5.25** | **4.50** |
| `success` | **`nord14` +2.9%L†** *(orig `#a3be8c` was 4.23 on `sel`)* | **`#abc395`** | **6.53** | **5.26** | **4.51** |
| `warning` | `nord13` | `#ebcb8b` | 8.00 | 6.44 | 5.52 |
| `danger` | **`nord11` +21.6%L†** *(orig `#bf616a` was 3.05 / 2.46 / 2.11)* | **`#dfb0b4`** | **6.55** | **5.27** | **4.52** |
| `info` | **`nord9` +11.2%L†** *(orig `#81a1c1` was 4.64 / 3.74 / 3.21)* | **`#a7bed4`** | **6.52** | **5.25** | **4.50** |
| `selection_fg` | `nord6` | `#eceff4` | 10.84 | 8.73 | **7.49** |
| `border` (deco) | `nord3` | `#4c566a` | 1.69 | 1.36 | 1.17 |
| `border_ui` (≥3:1) | **`nord3` +21.8%L†** | **`#818da4`** | **3.73** | **3.01** | 2.58 |
| `border_focus` | `nord8` | `#88c0d0` | **6.24** | **5.03** | **4.31** |
| `repo_core` | `nord9` +11.2%L† | `#a7bed4` | 6.52 | 5.25 | 4.50 |
| `repo_extra` | `nord14` +2.9%L† | `#abc395` | 6.53 | 5.26 | 4.51 |
| `repo_multilib` | **`nord12` +12.9%L†** *(orig `#d08770` was 4.39 / 3.54 / 3.03)* | **`#e0b1a1`** | **6.53** | **5.26** | **4.51** |
| `repo_aur` | `nord15` +12.2%L† | `#cdb4c8` | 6.52 | 5.25 | 4.50 |
| `repo_thirdparty` | **`nord7`† bumped** *(orig `#8fbcbb` was 4.14 on `sel`)* | **`#9ac3c2`** | **6.52** | **5.25** | **4.50** |

#### 5. Rosé Pine (main)
`bg #191724` (`base`) · `surface #1f1d2e` (`surface`) · `surface_alt #26233a` (`overlay`) · `selection_bg #26233a` (`overlay`)

| Role | Token / Fix | Hex | vs `bg` | vs `surface` | vs `sel` |
| :--- | :--- | :---: | :---: | :---: | :---: |
| `text` | `text` | `#e0def4` | 13.39 | 12.50 | 11.51 |
| `text_muted` | **`subtle`†** *(swapped from `muted #6e6a86`)* | **`#908caa`** | **5.48** | **5.12** | **4.71** |
| `accent` | `iris` | `#c4a7e7` | 8.43 | 7.88 | 7.25 |
| `accent_alt` | `rose` | `#ebbcba` | 10.45 | 9.76 | 8.99 |
| `success` | `foam` | `#9ccfd8` | 10.37 | 9.68 | 8.91 |
| `warning` | `gold` | `#f6c177` | 10.77 | 10.06 | 9.26 |
| `danger` | `love` | `#eb6f92` | 6.07 | 5.67 | 5.22 |
| `info` | **`pine` +10.9%L†** *(orig `#31748f` was 3.38 / 3.16 / 2.91)* | **`#3f96b8`** | **5.27** | **4.92** | **4.53** |
| `selection_fg` | `text` | `#e0def4` | 13.39 | 12.50 | **11.51** |
| `border` / `border_ui` | `muted` | `#6e6a86` | **3.42** | **3.20** | 2.94 |
| `border_focus` | `iris` | `#c4a7e7` | **8.43** | **7.88** | **7.25** |
| `repo_core` | `pine` +10.9%L† | `#3f96b8` | 5.27 | 4.92 | 4.53 |
| `repo_extra` | `foam` | `#9ccfd8` | 10.37 | 9.68 | 8.91 |
| `repo_multilib` | `gold` | `#f6c177` | 10.77 | 10.06 | 9.26 |
| `repo_aur` | `iris` | `#c4a7e7` | 8.43 | 7.88 | 7.25 |
| `repo_thirdparty` | `rose` | `#ebbcba` | 10.45 | 9.76 | 8.99 |

#### 6. Kanagawa (Wave)
`bg #1f1f28` (`sumiInk3`) · `surface #181820` (`sumiInk1`) · `surface_alt #2a2a37` (`sumiInk4`) · `selection_bg #223249` (`waveBlue1`)

| Role | Token / Fix | Hex | vs `bg` | vs `surface` | vs `sel` |
| :--- | :--- | :---: | :---: | :---: | :---: |
| `text` | `fujiWhite` | `#dcd7ba` | 11.26 | 12.16 | 8.93 |
| `text_muted` | **`katanaGray` +4.8%L†** *(orig `fujiGray #727169` was 3.33)* | **`#7d8989`** | **4.52** | **4.88** | 3.59 |
| `accent` | `crystalBlue` | `#7e9cd8` | 5.94 | 6.41 | 4.71 |
| `accent_alt` | **`oniViolet` +5.0%L†** *(orig `#957fb8` was 3.71 on `sel`)* | **`#a390c1`** | **5.69** | **6.15** | **4.52** |
| `success` | `springGreen` | `#98bb6c` | 7.52 | 8.12 | 5.96 |
| `warning` | `roninYellow` | `#ff9e3b` | 7.94 | 8.57 | 6.30 |
| `danger` | **`peachRed` +1.5%L†** *(orig `samuraiRed #e82424` was 3.66; `peachRed #ff5d62` was 4.32 on `sel`)* | **`#ff6569`** | **5.69** | **6.15** | **4.52** |
| `info` | **`springBlue`†** *(swapped from `dragonBlue #658594`)* | **`#7fb4ca`** | **7.23** | **7.80** | **5.73** |
| `selection_fg` | `fujiWhite` | `#dcd7ba` | 11.26 | 12.16 | **8.93** |
| `border` (deco) | `sumiInk6` | `#54546d` | 2.23 | 2.41 | 1.77 |
| `border_ui` (≥3:1) | **`sumiInk6` +8.4%L†** | **`#676785`** | **3.00** | **3.24** | 2.38 |
| `border_focus` | `crystalBlue` | `#7e9cd8` | **5.94** | **6.41** | **4.71** |
| `repo_core` | `crystalBlue` | `#7e9cd8` | 5.94 | 6.41 | 4.71 |
| `repo_extra` | `springGreen` | `#98bb6c` | 7.52 | 8.12 | 5.96 |
| `repo_multilib` | `surimiOrange` | `#ffa066` | 8.15 | 8.80 | 6.46 |
| `repo_aur` | `oniViolet` +5.0%L† | `#a390c1` | 5.69 | 6.15 | 4.52 |
| `repo_thirdparty` | `springBlue` | `#7fb4ca` | 7.23 | 7.80 | 5.73 |

### 3.4 Filled Repo-Badge Pill Contrast (Dark Foreground on Adjusted Repo Accent)

All 30 badge pills across the 6 adjusted palettes exceed AA 4.5:1 (minimum **5.27:1**):

| Palette | Pill `fg` | `core` | `extra` | `multilib` | `aur` | `thirdparty` |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| Tokyo Night (Night) | `#16161e` | 7.14 | 9.84 | 8.84 | 7.77 | 10.48 |
| Catppuccin Mocha | `#181825` | 8.34 | 11.81 | 9.92 | 8.64 | 11.29 |
| Gruvbox Dark (medium) | `#1d2021` | 6.40 | 7.94 | 6.49 | 6.37 | 7.79 |
| Nord | `#2e3440` | 6.52 | 6.53 | 6.53 | 6.52 | 6.52 |
| Rosé Pine (main) | `#191724` | 5.27 | 10.37 | 10.77 | 8.43 | 10.45 |
| Kanagawa (Wave) | `#181820` | 6.41 | 8.12 | 8.80 | 6.15 | 7.80 |

*(Note: Unadjusted Nord `repo_multilib #d08770` [4.39] and `repo_aur #b48ead` [4.41], and unadjusted Rosé Pine `repo_core #31748f` [3.38], all failed 4.5:1 in filled-pill mode — resolved by the §3.3 adjustments above.)*

### 3.5 Color-Vision-Deficiency (CVD) Separation Analysis

Simulated in **linear sRGB** using **Machado, Oliveira & Fernandes (2009/2010)** severity `1.0` matrices from [`colour-science/colour` `machado2010.py`](https://github.com/colour-science/colour/blob/develop/colour/blindness/datasets/machado2010.py), reporting **minimum pairwise CIEDE2000 (ΔE₀₀)** across `(success, warning, danger, info)` (values `< 10` indicate confusable pairs):

| Palette (raw status set) | Normal min ΔE₀₀ | Deuteranopia min (pair) | Protanopia min (pair) | Tritanopia min (pair) |
| :--- | :---: | :---: | :---: | :---: |
| **Tokyo Night** (`green`/`yellow`/`red`/`cyan`) | 26.5 (S–W) | **0.9** (S–W) ✗ | **5.5** (S–W) ✗ | 13.5 (W–D) |
| **Tokyo Night (fixed: `green1 #73daca` for `success`)** | 22.1 (S–I) | **12.7** (W–D; S–W=**27.3**) ✓ | **18.5** (S–D; S–W=**20.6**) ✓ | **3.7** (S–I) ⚠ |
| **Catppuccin Mocha** (`green`/`yellow`/`red`/`sky`) | 20.9 (S–W) | **5.5** (S–W) ✗ | **2.5** (S–W) ✗ | **8.5** (S–I) ✗ |
| **Catppuccin Mocha (fixed: `teal` + `blue`)** | 26.7 (S–W) | **12.2** (S–W=22.6, S–I=20.4) ✓ | **14.9** (S–W=14.9, S–I=25.4) ✓ | **10.2** (S–I) ✓ |
| **Gruvbox Dark** (`bright_green`/`yellow`/`red`/`aqua`) | 17.0 (S–I) | **6.2** (S–W; S–D=8.9) ✗ | **3.2** (S–W) ✗ | 16.6 (S–W) |
| **Nord** (`nord14`/`nord13`/`nord11`/`nord9`) | 18.8 (S–W) | **9.9** (S–W) ✗ | **6.7** (S–W) ✗ | 11.7 (S–I) |
| **Rosé Pine (main)** (`foam`/`gold`/`love`/`pine`) | 29.8 (S–I) | **20.3** (W–D) ✓ | **11.9** (D–I) ✓ | 17.5 (W–D) |
| **Kanagawa (Wave)** (`springGreen`/`roninYellow`/`samuraiRed`/`dragonBlue`) | 30.7 (W–D) | 10.3 (S–W) | **7.1** (S–W) ✗ | 17.2 (S–I) |
| *Okabe-Ito benchmark* (`#009e73`/`#e69f00`/`#d55e00`/`#56b4e9`) | 22.2 (W–D) | 12.5 (W–D) ✓ | 17.9 (S–W) ✓ | 12.2 (S–I) ✓ |

**Key takeaway:** Using yellow-green next to warm yellow/amber (`success` vs `warning`) collapses red-green CVD distinguishability in **5 of 6** palettes — worst of all in **Tokyo Night** (`ΔE₀₀ = 0.9`, literally below the ~1.0 just-noticeable difference). Shifting `success` to teal (`green1 #73daca` in Tokyo Night, `teal #94e2d5` in Catppuccin, naturally `foam #9ccfd8` in Rosé Pine) fixes deuteranopia/protanopia decisively. The remaining rare tritanopia tradeoff (`green1` vs `cyan` = 3.7 in Tokyo Night) reinforces why **SC 1.4.1 icon + label + color pairing is mandatory in every theme**.

### 3.6 Truecolor → xterm-256 → ANSI-16 Degradation & Depth Detection

#### Color-Depth Detection Strategy
Detect once at startup (do not re-probe per frame). Check crates [`supports-color`](https://ratatui.rs/recipes/render/choose-colors/), [`detect-terminal`](https://ratatui.rs/recipes/render/choose-colors/), [`termprofile`](https://ratatui.rs/recipes/render/choose-colors/), or replicate `anstyle-query` logic ([`anstyle-query/src/lib.rs`](https://github.com/rust-cli/anstyle/blob/main/crates/anstyle-query/src/lib.rs)):

1. Apply CLI/config overrides, then `CLICOLOR_FORCE`, then `NO_COLOR`, then `TERM=dumb` / unset `TERM`, then `CLICOLOR=0` (Section 2.6).
2. **Truecolor (24-bit):** `COLORTERM` equals `"truecolor"` or `"24bit"` (case-insensitive check safest), *or* known truecolor terminal env markers (when not downgraded by `screen`/`tmux` without `Tc`/`RGB`).
3. **256-color:** `TERM` contains `"256color"` or terminfo reports `max_colors >= 256`.
4. **ANSI-16:** Default color-capable terminal fallback (`TERM` set and not `"dumb"`).
5. **Monochrome (`NO_COLOR` / `dumb`):** Use `Color::Reset` + `Modifier::BOLD`, `Modifier::DIM`, `Modifier::UNDERLINED`, `Modifier::REVERSED` (crucial for selected row visibility!).

#### Exact xterm-256 Table Formula (`256colres.pl`)
Per Thomas Dickey's [`256colres.pl`](https://raw.githubusercontent.com/ThomasDickey/xterm-snapshots/master/256colres.pl):
- **Indices `0..15`:** Terminal-configured ANSI-16 colors (do *not* assume fixed RGB values — users customize them!).
- **Indices `16..231` (6×6×6 cube):** `code = 16 + 36*r + 6*g + b` for `r,g,b ∈ 0..5`; channel byte = `c == 0 ? 0 : c * 40 + 55` → `[0, 95, 135, 175, 215, 255]` (`0x00, 0x5f, 0x87, 0xaf, 0xd7, 0xff`).
- **Indices `232..255` (24-step grayscale ramp):** `level = 8 + 10 * (code - 232)` → `[8, 18, 28, ..., 238]` (omits pure black and white).

#### Measured Pitfalls: Euclidean sRGB vs CIELAB ΔE₇₆ vs CIEDE2000 (ΔE₀₀)
Computing nearest neighbors strictly across indices `16..255` reveals **both metrics have failure modes when used blindly**:

| Palette | `rgb` (Euclidean sRGB) `bg / surf / s_alt` | `ΔE₀₀` (CIEDE2000) `bg / surf / s_alt` | Concrete Pitfall Observed |
| :--- | :---: | :---: | :--- |
| **Tokyo Night (Night)** | `234 / 234 / 236` **COLLISION** | `234 / 233 / 236` ✓ | sRGB collapses `bg` (`#1a1b26`) and `surface` (`#16161e`) onto `234 (#1c1c1c)`. ΔE₀₀ snaps `selection_bg #3d59a1` to dark blue `25 (#005faf)` vs sRGB `61 (#5f5faf)`. |
| **Catppuccin Mocha** | `235 / 234 / 237` ✓ | `234 / 234 / 236` **COLLISION** | ΔE₀₀ collapses `base`/`mantle`; snaps `overlay0 #6c7086` from neutral gray `243` to violet `60 (#5f5f87)`. |
| **Gruvbox Dark (medium)** | `235 / 234 / 237` ✓ | `235 / 234 / 237` ✓ | ΔE₀₀ snaps `bright_red #fb4934` to glaring pure red `196 (#ff0000)` vs sRGB `203 (#ff5f5f)`! |
| **Nord** | `237 / 238 / 239` ✓ | `236 / 238 / 239` ✓ | 8 of 13 roles disagree between sRGB and ΔE₀₀; `border #4c566a` snaps `240` (gray) vs `60` (slate-violet). |
| **Rosé Pine (main)** | `234 / 235 / 236` ✓ | `234 / 234 / 235` **COLLISION** | ΔE₀₀ collapses `base`/`surface`; snaps `love #eb6f92` to `204 (#ff5f87)`. |
| **Kanagawa (Wave)** | `235 / 234 / 236` ✓ | `234 / 234 / 236` **COLLISION** | ΔE₀₀ collapses `sumiInk3`/`sumiInk1` and snaps `samuraiRed #e82424` to `196 (#ff0000)`. |

**Recommendation for xterm-256:** Do **not** run naive runtime quantization on every frame or assume either Euclidean sRGB or CIEDE2000 alone is collision-free. Precompute each theme's `Color::Indexed(u8)` table at compile/build time, seeded by CIEDE2000, then **explicitly review and pin** `bg`, `surface`, `surface_alt`, `selection_bg`, `text_muted`, and `danger` (no surface collisions, no `196` pure-red snaps), and verify contrast against `XTERM_256` RGB values in tests.

#### ANSI-16 ("terminal" Theme) Mapping
Inherits the user's terminal emulator palette automatically (no hardcoded RGB):

| Semantic Role | ANSI-16 `ratatui::style::Color` | Notes |
| :--- | :--- | :--- |
| `bg` / `surface` / `surface_alt` | `Color::Reset` (or `Color::Black` only if explicit opaque modal needed) | Respects user's terminal background & transparency |
| `text` | `Color::Reset` | Default terminal foreground |
| `text_muted` | `Color::DarkGray` (ANSI 8) — or `Color::Gray` + `DIM` | Caution: `DarkGray` fails 4.5:1 on some user themes; keep critical info in `Reset` |
| `border` / `border_focus` | `Color::DarkGray` / `Color::Blue` (or `Color::Cyan`) + `BOLD` | Active pane distinguished by border glyph weight (`┃`/`━` or `╭─╮` vs `┌─┐`) + color |
| `accent` / `accent_alt` | `Color::Blue` / `Color::Magenta` | Also consider `Color::Cyan` for visibility on dark blue terminals |
| `success` / `warning` / `danger` / `info` | `Color::Green` / `Color::Yellow` / `Color::Red` / `Color::Cyan` | Always paired with icon + label (SC 1.4.1) |
| `selection_bg` / `selection_fg` | `Modifier::REVERSED` (or `bg: Blue, fg: White` checked against snapshot) | `REVERSED` guarantees contrast on *both* light and dark terminal palettes! |
| Repo badges | `Blue`, `Green`, `Yellow`, `Magenta`, `Cyan` (distinct bracket/prefix tags) | Never rely on hue alone |

---

## 4. Recommendations & Contradictions / Refinements to the Brief

| Area | Assumption / Brief Guidance | Primary-Source Finding & Recommended Refinement |
| :--- | :--- | :--- |
| **Catalog serialization (`bincode`)** | Evaluating `bincode` alongside `rkyv` and `postcard` | **`bincode` is officially UNMAINTAINED** ([`RUSTSEC-2025-0141`](https://rustsec.org/advisories/RUSTSEC-2025-0141.html), 2025-12-16; GitHub archived Aug 2025). Drop `bincode` immediately; choose `rkyv` (with `bytecheck` + explicit schema header + atomic rename for `mmap`) or `postcard`. |
| **`rkyv` schema evolution & `mmap` safety** | Zero-copy mmap cache assumed straightforward | `rkyv` has **no built-in schema evolution**; layout changes break old caches. `memmap2::Mmap::map` is `unsafe` against concurrent truncation (`SIGBUS`). Always prefix a magic+version+alignment header, validate with `rkyv::access` (never `access_unchecked`), and write via temp-file + atomic `rename(2)`. |
| **Official Tokyo Night contrast & CVD** | Ship Tokyo Night (default) with official hexes | **3 real defects in upstream Tokyo Night:** (1) `comment #565f89` is **2.76:1** on Night `bg` (`2.35:1` on Storm) — unusable for body/muted text (use `#7b81a7` on Night / `#888eb0` on Storm, or official `fg_dark #a9b1d6`); (2) `blue0 #3d59a1` as `selection_bg` fails 4.5:1 for **every** fg role (`text` = 4.14:1, `danger` = 2.53:1) — use `bg_highlight #292e42`; (3) `green #9ece6a` vs `yellow #e0af68` collapses to **ΔE₀₀ = 0.9** under deuteranopia — swap `success` to official `green1 #73daca` (ΔE₀₀ = 27.3!). |
| **Other 5 palettes contrast** | Use official hexes directly while meeting WCAG AA 4.5:1 | **All 6** palettes fail 4.5:1 on their upstream `comment`/`muted`/`overlay0`/`nord3`/`fujiGray`/`gray_245` token. **Nord** fails AA on `danger` (`#bf616a`, 3.05:1 on `nord0` / 2.46:1 on `nord1`), `accent_alt`, `info`, and `repo_multilib` as well. Ship the documented §3.3 AA-adjusted roles (preferring official shade swaps first, minimal HSL lightness bumps second). |
| **Palette count (Kanagawa)** | `.agents/skills/rust-tui-conventions` lists 5 truecolor themes + ANSI-16; R3 brief adds Kanagawa (Wave) | Decide explicitly in `DESIGN.md` whether Kanagawa (Wave) ships in v2.0 as a 6th truecolor theme (+ ANSI-16 = 7 total) or stays reference-only. All WCAG ratios are verified here either way. |
| **Synchronized output (`CSI ?2026`)** | Contour's older table lists Alacritty/Konsole/VTE as "unknown"/"not yet" | Source inspection shows **Alacritty >= 0.13.0, Ghostty, Konsole, GNOME VTE, foot, Kitty, WezTerm, Contour, and iTerm2 all implement DEC mode 2026**. Ratatui does *not* emit it automatically unless the app wraps `terminal.draw()` in `crossterm`'s `BeginSynchronizedUpdate` / `EndSynchronizedUpdate`. Consider optional `DECRQM` probing + guaranteed `ESU` cleanup on panic. |
| **xterm-256 quantization** | Using CIELAB/CIEDE2000 automatically prevents naive RGB pitfalls | **Measured surprise:** CIEDE2000 fixes Tokyo Night's `bg`/`surface` collision, **but introduces collisions in Catppuccin Mocha, Rosé Pine, and Kanagawa** and snaps Gruvbox `#fb4934` / Kanagawa `#e82424` to glaring `196 (#ff0000)`. Precompute and hand-pin surface & status indices per theme instead of relying on unreviewed automatic quantization. |
| **`NO_MOTION` env var** | Treating `NO_MOTION` as a standard analogous to `NO_COLOR` | Unlike `NO_COLOR` (`no-color.org`), **no universal `NO_MOTION` / `REDUCED_MOTION` standard exists**. Treat `config.toml` `reduced_motion` + `--reduced-motion` as primary, and accept `NO_MOTION` / `REDUCED_MOTION` / `TERM=dumb` as best-effort overrides. |
| **Nerd Font auto-detection** | "Conservative auto-detect" for Nerd Font vs Unicode vs ASCII | Reliable auto-detection of Nerd Fonts is **impossible** (no portable font query; breaks across fallback chains and SSH). Auto-detect only `ascii` vs `unicode` (from `TERM`/locale), and make `nerd` explicit opt-in via config/CLI/env. |
| **Fuzzy matcher (`fuzzy-matcher` vs `nucleo`)** | Considering `skim` / `fuzzy-matcher` alternatives | `fuzzy-matcher` has not been updated on crates.io since **2020-10-04** (`0.3.7`). Use `nucleo` (wrapped behind an internal trait because its high-level API may still evolve) or `nucleo-matcher` for embedding. |
| **Sub-cell bar vs sparkline glyphs** | Both use block chars | Keep distinct constants: horizontal progress bars use `▏▎▍▌▋▊▉█` (U+258F..U+2588); vertical sparklines use `▁▂▃▄▅▆▇█` (U+2581..U+2588, Ratatui `symbols::bar::NINE_LEVELS`). Indeterminate spinners (`⠋⠙…` / `|/-\\`) stay visually distinct from bars. |
| **Tokyo Night default variant** | "Tokyo Night" (unspecified Night vs Storm) | Standardize on **Tokyo Night (Night)** (`bg #1a1b26`) over Storm (`bg #24283b`): Night achieves higher contrast across every role (e.g., `text` 10.59 vs 9.02, `danger` 6.46 vs 5.51) and requires smaller lightness adjustments for `text_muted` (+2.5%L vs +6.7%L). |
