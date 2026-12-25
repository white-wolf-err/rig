# TUI and Theming

`rig-tui` implements a pure Elm-architecture (TEA) interface with zero filesystem, process, network, or environment access. It builds on [Domain and identity](02-domain-and-identity.md), [Execution engine](03-execution-engine.md), [Backends and safety](04-backends-and-safety.md), and [Caches and operations](05-caches-and-operations.md).

## TEA loop

**The problem.** Mixing subprocess calls and UI rendering creates untestable screens, stalls the event loop, and leaks terminal state.

**The concept.** All UI state lives in [`AppState`](../reference/rig-tui.md#appstate). Events arrive as [`Msg`](../reference/rig-tui.md#msg), pure transitions run in [`update`](../reference/rig-tui.md#update) returning a list of **Effect** values ([`Effect`](../reference/rig-tui.md#effect)), and [`view`](../reference/rig-tui.md#view) draws the frame. The `rig` binary executes each [`Effect`](../reference/rig-tui.md#effect) asynchronously, caps draws at 60 fps (`DEC ?2026` synchronized updates), and sleeps with zero idle redraws when nothing changes.

Active overlays live in [`ModalState`](../reference/rig-tui.md#modalstate):

- Help (`?`) and narrow-screen detail overlay (`d`)
- Dry-run confirmation ([`ConfirmModalState`](../reference/rig-tui.md#confirmmodalstate))
- Masked sudo prompt ([`PasswordModalState`](../reference/rig-tui.md#passwordmodalstate) backed by zeroized [`PasswordBuffer`](../reference/rig-tui.md#passwordbuffer))
- Transaction progress and completion summary ([`ExecModalState`](../reference/rig-tui.md#execmodalstate), [`ExecCompletion`](../reference/rig-tui.md#execcompletion))
- Missing-source installer prompt ([`MissingSourceModalState`](../reference/rig-tui.md#missingsourcemodalstate))
- AUR helper picker ([`AurHelperPickerState`](../reference/rig-tui.md#aurhelperpickerstate))
- Live Settings menu ([`SettingsModalState`](../reference/rig-tui.md#settingsmodalstate), [`SettingId`](../reference/rig-tui.md#settingid), [`SettingChange`](../reference/rig-tui.md#settingchange))
- Add Custom Repository modal ([`AddRepoModalState`](../reference/rig-tui.md#addrepomodalstate))
- Opt-in PKGBUILD review/diff viewer ([`PkgbuildModalState`](../reference/rig-tui.md#pkgbuildmodalstate))

Focus moves between [`FocusPane`](../reference/rig-tui.md#focuspane) (`List` and `Search`). Real catalog counters are cached in [`CatalogCounts`](../reference/rig-tui.md#catalogcounts), host availability badges in [`SourceStatus`](../reference/rig-tui.md#sourcestatus), and lazy source states in [`AurCatalogState`](../reference/rig-tui.md#aurcatalogstate), [`FlatpakCatalogState`](../reference/rig-tui.md#flatpakcatalogstate), and [`SnapCatalogState`](../reference/rig-tui.md#snapcatalogstate). Detail entries are LRU-bounded by [`MAX_DETAIL_CACHE_ENTRIES`](../reference/rig-tui.md#max_detail_cache_entries).

## Filter chips

**The problem.** Users need fast one-key pivots between `All`, `AUR`, `Flatpak`, `Snap`, `Installed`, `Updates`, `Not Installed`, and individual repos without typing query syntax.

**The concept.** A **Filter Chip** ([`ChipFilter`](../reference/rig-tui.md#chipfilter)) sits horizontally in the `Filter [h/l]` bar (`Remove` tab adds [`RemoveFilter`](../reference/rig-tui.md#removefilter) chips cycled with `f`). Duplicate backend repo chips (such as `Repo("aur")` when the `AUR` chip is shown) are hidden automatically.

## Keymap registry

**The problem.** Separate input handlers, footer hints, and help screens drift out of sync.

**The concept.** One **Keymap** drives everything: [`KEYBINDINGS`](../reference/rig-tui.md#keybindings) defines default [`KeyBinding`](../reference/rig-tui.md#keybinding) entries keyed by [`KeyContext`](../reference/rig-tui.md#keycontext) and [`Action`](../reference/rig-tui.md#action). [`Keymap`](../reference/rig-tui.md#keymap) merges optional `[keys]` overrides parsed via [`parse_key_spec`](../reference/rig-tui.md#parse_key_spec) and formatted via [`format_key_event`](../reference/rig-tui.md#format_key_event) into [`ResolvedKeyBinding`](../reference/rig-tui.md#resolvedkeybinding) values. [`lookup_action`](../reference/rig-tui.md#lookup_action), [`footer_hints`](../reference/rig-tui.md#footer_hints), and [`help_sections`](../reference/rig-tui.md#help_sections) read the same registry. See [Keybindings Reference](../reference/keybindings.md).

## Search engine

**The problem.** Substring matching across 100k+ packages stalls input or buries exact package-name matches beneath noisy description hits.

**The concept.** [`SearchEngine`](../reference/rig-tui.md#searchengine) abstracts incremental fuzzy filtering returning [`SearchOutcome`](../reference/rig-tui.md#searchoutcome). [`NucleoSearchEngine`](../reference/rig-tui.md#nucleosearchengine) wraps `nucleo` with tab bitsets, reused scratch buffers, and exact/prefix name ranking so 100k-package queries finish under `16 ms` (enforced by CI). Pure helpers [`filter_indices`](../reference/rig-tui.md#filter_indices), [`filter_indices_with_chip`](../reference/rig-tui.md#filter_indices_with_chip), [`filter_indices_with_remove`](../reference/rig-tui.md#filter_indices_with_remove), [`matches_chip_filter`](../reference/rig-tui.md#matches_chip_filter), [`matches_remove_filter`](../reference/rig-tui.md#matches_remove_filter), and [`matches_tab_and_filters`](../reference/rig-tui.md#matches_tab_and_filters) handle zero-text chip views synchronously.

## Embedded terminal and progress

[`TermPaneWidget`](../reference/rig-tui.md#termpanewidget) renders an immutable [`TermSnapshot`](../reference/rig-core.md#termsnapshot) straight into a Ratatui `Buffer`, respects monochrome downgrades, skips wide-char trailing cells, and hides the cursor once a command exits (`show_cursor(false)`).

- [`exec_term_inner_size`](../reference/rig-tui.md#exec_term_inner_size) and [`exec_term_inner_size_for`](../reference/rig-tui.md#exec_term_inner_size_for) compute exact PTY dimensions matching the modal pane.
- [`format_subcell_bar`](../reference/rig-tui.md#format_subcell_bar) draws `▏▎▍▌▋▊▉█` bars strictly from observed values (values below `1.0` never render completely full).
- [`format_speed_sparkline`](../reference/rig-tui.md#format_speed_sparkline) renders real observed throughput samples and stays empty when no speed samples exist.
- On exit, `ExecFinished` auto-switches to the Summary screen (unless scrolled up reading history), turns the outer border `success`/`warning`/`danger`, draws a full-width inverted banner, hides the cursor, and displays the most recent tail lines.

## PKGBUILD review helpers

When `general.pkgbuild_review = true`, pure helpers in `rig-tui::pkgbuild` compare the fetched `PKGBUILD` against a saved baseline: [`compute_unified_diff`](../reference/rig-tui.md#compute_unified_diff) returns [`PkgbuildDiff`](../reference/rig-tui.md#pkgbuilddiff) composed of [`DiffLine`](../reference/rig-tui.md#diffline) and [`DiffLineKind`](../reference/rig-tui.md#difflinekind) entries, and [`scan_pkgbuild_notes`](../reference/rig-tui.md#scan_pkgbuild_notes) reports factual [`PkgbuildNote`](../reference/rig-tui.md#pkgbuildnote) shell-pattern hits while ignoring comments.

## Themes, color depth, and icons

[`BUILTIN_THEMES`](../reference/rig-tui.md#builtin_themes) ships seven palettes (`terminal` default, `tokyo-night`, `catppuccin-mocha`, `gruvbox-dark`, `nord`, `rose-pine`, `kanagawa-wave`) defined by [`PaletteSpec`](../reference/rig-tui.md#palettespec) and retrieved with [`builtin_palette`](../reference/rig-tui.md#builtin_palette).

- [`detect_color_depth`](../reference/rig-tui.md#detect_color_depth) evaluates [`ColorEnv`](../reference/rig-tui.md#colorenv) to return [`ColorDepth`](../reference/rig-tui.md#colordepth) (`Monochrome`, `Ansi16`, `Xterm256`, or `Truecolor`), honoring `NO_COLOR`, `TERM=dumb`, and `CLICOLOR=0`.
- [`resolve_theme`](../reference/rig-tui.md#resolve_theme) and [`resolve_custom_theme`](../reference/rig-tui.md#resolve_custom_theme) (from [`ThemeOverride`](../reference/rig-tui.md#themeoverride) and [`parse_hex_rgb`](../reference/rig-tui.md#parse_hex_rgb)) return [`ResolvedTheme`](../reference/rig-tui.md#resolvedtheme), downgrading RGB with [`rgb_to_xterm256`](../reference/rig-tui.md#rgb_to_xterm256).
- [`contrast_ratio`](../reference/rig-tui.md#contrast_ratio) and [`theme_contrast_warnings`](../reference/rig-tui.md#theme_contrast_warnings) flag low-contrast custom overrides.
- [`detect_icon_mode`](../reference/rig-tui.md#detect_icon_mode) selects [`IconSet`](../reference/rig-tui.md#iconset) strictly between `Ascii` and `Unicode` automatically (`Nerd` is explicit opt-in).

## Responsive layout and mouse hit-testing

One responsive layout adapts across [`LayoutBreakpoint`](../reference/rig-tui.md#layoutbreakpoint) (`Narrow`, `Medium`, `Wide`) returning [`LayoutRects`](../reference/rig-tui.md#layoutrects). Mouse events resolve via [`hit_test`](../reference/rig-tui.md#hit_test) into [`HitTarget`](../reference/rig-tui.md#hittarget) ([`TabHit`](../reference/rig-tui.md#tabhit), [`ChipHit`](../reference/rig-tui.md#chiphit)), while [`point_in_detail_pane`](../reference/rig-tui.md#point_in_detail_pane) routes wheel scrolling. Scroll bounds are computed by [`detail_max_scroll`](../reference/rig-tui.md#detail_max_scroll), [`confirm_max_scroll`](../reference/rig-tui.md#confirm_max_scroll), and [`pkgbuild_max_scroll`](../reference/rig-tui.md#pkgbuild_max_scroll).

---

You have finished Learn. Next, pick a task in [Guides](../README.md#guides) or look up exact signatures in [Reference](../README.md#reference).
