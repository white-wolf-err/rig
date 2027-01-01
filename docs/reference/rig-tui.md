# `rig-tui` Exports Reference

Hand-written entry for every public export in `crates/rig-tui/src/lib.rs` (pure TEA UI, zero OS I/O, `#![forbid(unsafe_code)]`).

## Keymap

### `Action`
- Typed UI action enum covering navigation, actions, overlays, settings, and custom repos.
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `KEYBINDINGS`
- Single-source-of-truth slice of default [`KeyBinding`](#keybinding) definitions.
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `KeyBinding`
- Static definition of one default binding (context, keys label, short label, description, footer flag, action).
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `KeyContext`
- Binding scope (`Global`, `List`, `Search`, `Overlay`).
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `Keymap`
- Runtime keymap merging [`KEYBINDINGS`](#keybindings) with `[keys]` overrides and reporting conflicts.
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `ResolvedKeyBinding`
- Owned keybinding record after applying user overrides.
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `footer_hints`
- Returns the subset of [`KEYBINDINGS`](#keybindings) marked for display in the footer.
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `format_key_event`
- Formats a `KeyEvent` into a human-readable keycap label.
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `help_sections`
- Groups [`KEYBINDINGS`](#keybindings) into Help modal sections.
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `lookup_action`
- Resolves a raw default `KeyEvent` into an [`Action`](#action) for the current focus/modal context.
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `parse_key_spec`
- Parses human-readable `[keys]` specs (`Ctrl+q`, `Alt+j`, `Shift+Tab`, `F1`, `Space`, etc.).
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

## PKGBUILD review helpers

### `DiffLine`
- Single line inside a [`PkgbuildDiff`](#pkgbuilddiff) with line numbers and [`DiffLineKind`](#difflinekind).
- Learn: [PKGBUILD review helpers](../learn/06-tui-and-theming.md#pkgbuild-review-helpers).

### `DiffLineKind`
- Diff line classification (`Context`, `Added`, `Removed`).
- Learn: [PKGBUILD review helpers](../learn/06-tui-and-theming.md#pkgbuild-review-helpers).

### `PkgbuildDiff`
- Result of [`compute_unified_diff`](#compute_unified_diff).
- Learn: [PKGBUILD review helpers](../learn/06-tui-and-theming.md#pkgbuild-review-helpers).

### `PkgbuildNote`
- Factual non-comment shell-pattern note returned by [`scan_pkgbuild_notes`](#scan_pkgbuild_notes).
- Learn: [PKGBUILD review helpers](../learn/06-tui-and-theming.md#pkgbuild-review-helpers).

### `compute_unified_diff`
- Bounded LCS unified diff between saved baseline and fetched `PKGBUILD` text.
- Learn: [PKGBUILD review helpers](../learn/06-tui-and-theming.md#pkgbuild-review-helpers).

### `scan_pkgbuild_notes`
- Scans non-comment `PKGBUILD` lines for notable shell patterns.
- Learn: [PKGBUILD review helpers](../learn/06-tui-and-theming.md#pkgbuild-review-helpers).

## Progress and terminal widgets

### `TermPaneWidget`
- Ratatui widget rendering an immutable `TermSnapshot` with color downgrade, wide-char handling, and optional `show_cursor(bool)`.
- Learn: [Embedded terminal and progress](../learn/06-tui-and-theming.md#embedded-terminal-and-progress).

### `exec_term_inner_size`
- Computes default inner PTY `(cols, rows)` for the execution modal viewport.
- Learn: [Embedded terminal and progress](../learn/06-tui-and-theming.md#embedded-terminal-and-progress).

### `exec_term_inner_size_for`
- Computes exact inner PTY `(cols, rows)` for a given progress header height.
- Learn: [Embedded terminal and progress](../learn/06-tui-and-theming.md#embedded-terminal-and-progress).

### `format_speed_sparkline`
- Formats real observed throughput samples into a sparkline string plus peak bytes/sec.
- Learn: [Embedded terminal and progress](../learn/06-tui-and-theming.md#embedded-terminal-and-progress).

### `format_subcell_bar`
- Formats a strict sub-cell bar (`▏▎▍▌▋▊▉█`) from an observed ratio without showing full below `1.0`.
- Learn: [Embedded terminal and progress](../learn/06-tui-and-theming.md#embedded-terminal-and-progress).

## Search

### `NucleoSearchEngine`
- Parallel `nucleo` matcher implementing [`SearchEngine`](#searchengine) with tab bitsets and exact/prefix ranking.
- Learn: [Search engine](../learn/06-tui-and-theming.md#search-engine).

### `SearchEngine`
- Trait abstracting incremental fuzzy filtering over a `Catalog`.
- Learn: [Search engine](../learn/06-tui-and-theming.md#search-engine).

### `SearchOutcome`
- Ranked indices, character highlight spans, and running flag returned by [`SearchEngine`](#searchengine).
- Learn: [Search engine](../learn/06-tui-and-theming.md#search-engine).

### `filter_indices`
- Filters catalog indices for a tab and parsed query.
- Learn: [Search engine](../learn/06-tui-and-theming.md#search-engine).

### `filter_indices_with_chip`
- Filters catalog indices for a tab, [`ChipFilter`](#chipfilter), and parsed query.
- Learn: [Search engine](../learn/06-tui-and-theming.md#search-engine).

### `filter_indices_with_remove`
- Filters catalog indices for the `Remove` tab using [`RemoveFilter`](#removefilter).
- Learn: [Search engine](../learn/06-tui-and-theming.md#search-engine).

### `matches_chip_filter`
- Predicate checking one package against a [`ChipFilter`](#chipfilter).
- Learn: [Search engine](../learn/06-tui-and-theming.md#search-engine).

### `matches_remove_filter`
- Predicate checking one package against a [`RemoveFilter`](#removefilter).
- Learn: [Search engine](../learn/06-tui-and-theming.md#search-engine).

### `matches_tab_and_filters`
- Combined predicate across tab, chip, and structured query filters.
- Learn: [Search engine](../learn/06-tui-and-theming.md#search-engine).

## State

### `AddRepoModalState`
- Input buffer and live validated `PlannedRepoCommand` preview for the `a` modal.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `AppState`
- Single source of truth holding catalog, selection, filters, caches, theme, keymap, settings, and active modal.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `AurCatalogState`
- Lazy loading state for the full AUR catalog (`Idle`, `Loading`, `Ready`, `Failed`).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `AurHelperPickerState`
- Selection state for the Arch AUR helper picker modal (`A`).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `CatalogCounts`
- Precomputed real package counts per tab/state refreshed only on catalog change.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `ChipFilter`
- Horizontal quick-filter chip (`All`, `AUR`, `Flatpak`, `Snap`, `Installed`, `Updates`, `NotInstalled`, `Explicit`, `Orphans`, `Foreign`, `Repo`).
- Learn: [Filter chips](../learn/06-tui-and-theming.md#filter-chips).

### `CleanCategoryId`
- Selectable cleanup category inside the Maintenance / Clean overlay (`NativeCache`, `UninstalledCache`, `Orphans`, `AurCache`, `FlatpakUnused`, `RigCache`).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `CleanItemSummary`
- Honest measured cleanup summary for one [`CleanCategoryId`](#cleancategoryid) (real bytes/counts or `None` when unmeasurable).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `CleanModalState`
- Overlay state for the interactive Maintenance / Clean modal (opened via `c` inside Status).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `CleanReportSnapshot`
- Read-only cleanup inspection payload rendered inside [`CleanModalState`](#cleanmodalstate).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `ConfirmModalState`
- Dry-run plan preview state including protected-target `CONFIRM` input.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `ExecCompletion`
- Completed execution outcome (exit code, interrupt flag, success, tail lines, applied changes, plan sizes).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `ExecModalState`
- Live progress and finished summary modal state (auto-collapses to summary when `scroll_offset == 0`).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop), [Embedded terminal and progress](../learn/06-tui-and-theming.md#embedded-terminal-and-progress).

### `FlatpakCatalogState`
- Lazy loading state for the full Flatpak remote catalog.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `FocusPane`
- Active primary focus (`List` or `Search`).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `MAX_DETAIL_CACHE_ENTRIES`
- Upper bound (`512`) for the LRU package-detail cache.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `MissingSourceModalState`
- Prompt state for optional missing sources (`AurHelper`, `Flatpak`).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `ModalState`
- Active overlay enum covering Help, Detail, Confirm, Password, Exec, MissingSource, AurHelperPicker, Settings, AddRepo, and Pkgbuild.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `PasswordBuffer`
- Zeroizing secret password buffer with redacted `Debug` output.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `PasswordModalState`
- Masked sudo prompt state holding a [`PasswordBuffer`](#passwordbuffer) and pending plan.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `PkgbuildModalState`
- State for the opt-in AUR `PKGBUILD` source/diff viewer (`v`).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop), [PKGBUILD review helpers](../learn/06-tui-and-theming.md#pkgbuild-review-helpers).

### `RemoveFilter`
- Quick filter states specific to the `Remove` tab (`f`).
- Learn: [Filter chips](../learn/06-tui-and-theming.md#filter-chips).

### `SettingId`
- Enum listing every real persisted setting exposed in the `,` Settings menu (hiding Arch-only items off Arch).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `SettingsModalState`
- Cursor state for the `,` Settings menu.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `SnapCatalogState`
- Lazy loading state for bare `snap find` featured Snap Store results.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `SourceStatus`
- Header availability badges for AUR helpers, Flatpak, and Snap.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `StatusModalState`
- Loading, error, and snapshot state for the `S` System Status & Package Metrics overlay.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `SystemStatusSnapshot`
- Pure snapshot of real package counts, sizes, update counts, locks, cache size, drift, reboot hint, and last transaction passed from `rig` to `rig-tui`.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

## Themes and icons

### `BUILTIN_THEMES`
- Ordered slice of built-in palette IDs cycled by `t`.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `ColorDepth`
- Detected terminal color depth (`Monochrome`, `Ansi16`, `Xterm256`, `Truecolor`).
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `ColorEnv`
- Pure snapshot of color-related environment variables and config flags.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `IconSet`
- Concrete glyph bundle for `Ascii`, `Unicode`, or opt-in `Nerd` mode.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `PaletteSpec`
- Raw semantic palette specification for a built-in theme.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `ResolvedTheme`
- Color-depth-resolved styles and palette roles ready for rendering.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `ThemeOverride`
- Parsed custom theme TOML overrides layered onto a built-in base palette.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `builtin_palette`
- Returns the [`PaletteSpec`](#palettespec) for a built-in theme ID.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `contrast_ratio`
- Computes WCAG luminance contrast ratio between two RGB colors.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `detect_color_depth`
- Resolves [`ColorDepth`](#colordepth) from [`ColorEnv`](#colorenv) following CLI > config > `CLICOLOR_FORCE` > `NO_COLOR` > `TERM` precedence.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `detect_icon_mode`
- Selects [`IconSet`](#iconset) (`Auto` picks strictly between `Ascii` and `Unicode`).
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `parse_hex_rgb`
- Parses `#RRGGBB` hex strings into `(u8, u8, u8)`.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `resolve_custom_theme`
- Applies a [`ThemeOverride`](#themeoverride) onto its base palette and downgrades for [`ColorDepth`](#colordepth).
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `resolve_theme`
- Resolves a `ThemeId` into a [`ResolvedTheme`](#resolvedtheme).
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `rgb_to_xterm256`
- Approximates a 24-bit RGB color to the nearest xterm-256 index.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `theme_contrast_warnings`
- Returns warnings for custom theme color pairs falling below readable WCAG thresholds.
- Learn: [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

## Update loop

### `Effect`
- Pure side-effect description returned by [`update`](#update) and executed by the `rig` binary.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `Msg`
- Input/event message enum fed into [`update`](#update).
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `SettingChange`
- Typed persistence payload emitted when editing settings inside the `,` modal.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `update`
- Pure state transition function `(state: &mut AppState, msg: Msg) -> Vec<Effect>`.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

## View & layout

### `ChipHit`
- Clickable bounding rect for one filter chip.
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `HitTarget`
- Semantic mouse hit target returned by [`hit_test`](#hit_test).
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `LayoutBreakpoint`
- Viewport breakpoint (`Narrow`, `Medium`, `Wide`).
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `LayoutRects`
- Computed layout rectangles for header, search, chips, list, detail, and footer panes.
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `TabHit`
- Clickable bounding rect for one top tab.
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `confirm_max_scroll`
- Maximum scroll offset for the Confirm modal body.
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `detail_max_scroll`
- Maximum scroll offset for the Package Info pane/overlay.
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `hit_test`
- Maps `(col, row)` mouse clicks to a [`HitTarget`](#hittarget).
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `pkgbuild_max_scroll`
- Maximum scroll offset for the PKGBUILD viewer modal.
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `point_in_detail_pane`
- Returns `true` when `(col, row)` lies inside the Package Info pane.
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `view`
- Pure Ratatui render function drawing [`AppState`](#appstate) onto a `Frame`.
- Learn: [TEA loop](../learn/06-tui-and-theming.md#tea-loop).
