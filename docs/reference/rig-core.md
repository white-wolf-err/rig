# `rig-core` Exports Reference

Hand-written entry for every public export in `crates/rig-core/src/lib.rs` (zero I/O, zero async, `#![forbid(unsafe_code)]`).

## Bytes

### `ByteSize`
- Newtype wrapping exact integer byte count (`u64`).
- Learn: [Byte sizes](../learn/02-domain-and-identity.md#byte-sizes).

### `ParseBytesError`
- Error returned by [`parse_bytes`](#parse_bytes) on empty, negative, overflowing, or unitless input.
- Learn: [Byte sizes](../learn/02-domain-and-identity.md#byte-sizes).

### `format_bytes_compact`
- Formats a [`ByteSize`](#bytesize) in compact SI units for narrow table columns.
- Learn: [Byte sizes](../learn/02-domain-and-identity.md#byte-sizes).

### `format_bytes_iec`
- Formats a [`ByteSize`](#bytesize) in binary IEC units (`B`, `KiB`, `MiB`, `GiB`).
- Learn: [Byte sizes](../learn/02-domain-and-identity.md#byte-sizes).

### `parse_bytes`
- Parses decimal SI (`KB`, `MB`, `GB`) and binary IEC (`KiB`, `MiB`, `GiB`) strings into [`ByteSize`](#bytesize) without truncating fractional digits.
- Learn: [Byte sizes](../learn/02-domain-and-identity.md#byte-sizes).

## Configuration

### `AskpassMode`
- Enum choosing interactive `Pty` or Unix-socket `Socket` sudo password prompts.
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types), [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

### `AurHelperMode`
- Enum selecting AUR helper preference (`Auto`, `Paru`, `Yay`, `None`).
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types), [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `ColorMode`
- Enum overriding terminal color detection (`Auto`, `Always`, `Never`).
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types), [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `Config`
- Root persisted schema for `$XDG_CONFIG_HOME/rig/config.toml` (`general`, `search`, `updates`, `keys`).
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types).

### `EscalatorMode`
- Enum selecting privilege escalator policy (`Auto`, `Sudo`, `Doas`).
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types), [Privilege isolation and askpass](../learn/03-execution-engine.md#privilege-isolation-and-askpass).

### `FetchPolicy`
- Enum selecting per-source catalog lookup policy (`Cached`, `Live`).
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types).

### `FlatpakDefaultScope`
- Enum selecting default Flatpak install scope (`User`, `System`) convertible via `to_pkg_scope`.
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types).

### `IconMode`
- Enum selecting icon glyphs (`Auto`, `Ascii`, `Unicode`, `Nerd`).
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types), [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `MissingSourceKind`
- Optional external source reported missing (`AurHelper`, `Flatpak`).
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types).

### `SearchConfig`
- Search matching options (`smart_case`, `normalize_latin`).
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types), [Search engine](../learn/06-tui-and-theming.md#search-engine).

### `Tab`
- Top-level TUI tabs (`Install`, `Remove`, `Updates`).
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types), [TEA loop](../learn/06-tui-and-theming.md#tea-loop).

### `ThemeId`
- Built-in palette identifier or `Custom(String)` theme file stem.
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types), [Themes, color depth, and icons](../learn/06-tui-and-theming.md#themes-color-depth-and-icons).

### `UpdateSchedule`
- Enum specifying update-check schedule cadence (`Off`, `Daily`, `TwiceWeekly`, `Weekly`, `Custom(String)`).
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types).

### `UpdatesConfig`
- Persisted `[updates]` section (`schedule`, `notify`, `refresh_cache`, `guided_checklist`, `background_warmup`).
- Learn: [Configuration types](../learn/02-domain-and-identity.md#configuration-types).

## Identity & transactions

### `AppliedChange`
- Typed post-transaction record (`op`, `key`, version transition) emitted strictly on exit code `0`.
- Learn: [Transactions, plans, and reconciliation](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).

### `BackendId`
- Enum of all 8 supported package-manager backends (`Arch`, `Aur`, `Apt`, `Dnf`, `Flatpak`, `Snap`, `Zypper`, `Apk`).
- Learn: [Canonical package identity](../learn/02-domain-and-identity.md#canonical-package-identity).

### `Catalog`
- Snapshot of `Package` entries plus computed `RepoSummary` counts and `distro_id`.
- Learn: [Catalogs](../learn/02-domain-and-identity.md#catalogs).

### `InstalledEntry`
- Authoritative installed package record merged into a `Catalog` by [`reconcile_installed`](#reconcile_installed).
- Learn: [Catalogs](../learn/02-domain-and-identity.md#catalogs).

### `LockStatus`
- Observed lock state (`Unlocked`, `Locked`, or honest `Unknown` on `EACCES`).
- Learn: [Lock detection](../learn/03-execution-engine.md#lock-detection).

### `Package`
- Single catalog row keyed by [`PkgKey`](#pkgkey) with versions, description, sizes, and state flags.
- Learn: [Catalogs](../learn/02-domain-and-identity.md#catalogs).

### `PkgDetail`
- Lazy extended package metadata (maintainer, license, URL, deps, reverse deps, checksums).
- Learn: [Catalogs](../learn/02-domain-and-identity.md#catalogs).

### `PkgId`
- Compact string wrapper for package identifiers.
- Learn: [Canonical package identity](../learn/02-domain-and-identity.md#canonical-package-identity).

### `PkgKey`
- Canonical 4-tuple identity `(backend, repo, scope, name)`.
- Learn: [Canonical package identity](../learn/02-domain-and-identity.md#canonical-package-identity).

### `PkgScope`
- Installation scope (`System`, `User`) separating overlapping Flatpak installs.
- Learn: [Canonical package identity](../learn/02-domain-and-identity.md#canonical-package-identity).

### `RepoSummary`
- Aggregated count and backend tag for one repository inside a [`Catalog`](#catalog).
- Learn: [Catalogs](../learn/02-domain-and-identity.md#catalogs).

### `TxOp`
- Transaction operation variant (`Install`, `Upgrade`, `Remove`, `Purge`, `Downgrade`, `Reinstall`).
- Learn: [Transactions, plans, and reconciliation](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).

### `TxPlan`
- Dry-run preview containing install/upgrade/remove sets, explicit targets, sizes, warnings, and conflicts.
- Learn: [Transactions, plans, and reconciliation](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).

### `TxRequest`
- User intent passed into backend dry-run planning (`install`, `remove`, `upgrade`).
- Learn: [Transactions, plans, and reconciliation](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).

### `UserError`
- User-facing structured error type carrying context without internal stack noise.
- Learn: [Transactions, plans, and reconciliation](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).

### `ValidationStatus`
- Backend runtime verification marker (`Verified` vs. `Unverified { reason }`).
- Learn: [Backend trait](../learn/04-backends-and-safety.md#backend-trait).

### `reconcile_installed`
- Merges authoritative [`InstalledEntry`](#installedentry) state into a [`Catalog`](#catalog) in place, clearing stale `foreign` and `has_update` flags.
- Learn: [Catalogs](../learn/02-domain-and-identity.md#catalogs).

## Input

### `KeyCode`
- Pure key code enum decoupled from `crossterm`.
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `KeyEvent`
- Pure key event combining [`KeyCode`](#keycode) and [`KeyModifiers`](#keymodifiers).
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `KeyModifiers`
- Bit flags (`ctrl`, `alt`, `shift`) for key and mouse events.
- Learn: [Keymap registry](../learn/06-tui-and-theming.md#keymap-registry).

### `MouseButton`
- Pure mouse button enum (`Left`, `Right`, `Middle`).
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `MouseEvent`
- Pure mouse event carrying kind, column, row, and modifiers.
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

### `MouseEventKind`
- Pure mouse event kind (`Down`, `Up`, `ScrollUp`, `ScrollDown`, etc.).
- Learn: [Responsive layout and mouse hit-testing](../learn/06-tui-and-theming.md#responsive-layout-and-mouse-hit-testing).

## Progress

### `PhaseKind`
- Ordered transaction phase (`Sync`, `Download`, `Verify`, `Install`, `Hooks`).
- Learn: [Progress signals and honesty](../learn/03-execution-engine.md#progress-signals-and-honesty).

### `PhaseStatus`
- Phase lifecycle state (`Pending`, `Active(ProgressSignal)`, `Done`, `Failed`).
- Learn: [Progress signals and honesty](../learn/03-execution-engine.md#progress-signals-and-honesty).

### `PhaseStep`
- Pairs a [`PhaseKind`](#phasekind) with its current [`PhaseStatus`](#phasestatus).
- Learn: [Progress signals and honesty](../learn/03-execution-engine.md#progress-signals-and-honesty).

### `PkgStep`
- Per-package progress state used to count deduplicated completions honestly.
- Learn: [Progress signals and honesty](../learn/03-execution-engine.md#progress-signals-and-honesty).

### `ProgressSignal`
- Either observed `Determinate` values or honest `Indeterminate { label }`.
- Learn: [Progress signals and honesty](../learn/03-execution-engine.md#progress-signals-and-honesty).

### `ProgressState`
- Monotonic transaction progress container tracking phases, per-package steps, elapsed time, and real speed samples.
- Learn: [Progress signals and honesty](../learn/03-execution-engine.md#progress-signals-and-honesty).

## Query AST

### `FilterTerm`
- Negatable structured filter predicate (`Repo`, `Status`, `Source`, `Size`).
- Learn: [Query AST](../learn/02-domain-and-identity.md#query-ast).

### `QueryAst`
- Parsed query holding `free_text`, structured `filters`, and honest `diagnostics`.
- Learn: [Query AST](../learn/02-domain-and-identity.md#query-ast).

### `QueryDiagnostic`
- Syntax or unit warning emitted instead of silently ignoring a bad filter token.
- Learn: [Query AST](../learn/02-domain-and-identity.md#query-ast).

### `SizeCmp`
- Size comparison operator (`Gt`, `Ge`, `Lt`, `Le`, `Eq`).
- Learn: [Query AST](../learn/02-domain-and-identity.md#query-ast).

### `SizeFilter`
- Parsed `size:` predicate pairing [`SizeCmp`](#sizecmp) with [`ByteSize`](#bytesize).
- Learn: [Query AST](../learn/02-domain-and-identity.md#query-ast).

### `StatusFilter`
- Values accepted by `is:` (`installed`, `explicit`, `dep`, `orphan`, `update`, `foreign`).
- Learn: [Query AST](../learn/02-domain-and-identity.md#query-ast).

### `parse_query`
- Parses raw search text into a [`QueryAst`](#queryast) with diagnostics.
- Learn: [Query AST](../learn/02-domain-and-identity.md#query-ast).

## Custom repositories

### `CustomRepoSpec`
- Validated structured repository spec (`FlatpakRemote`, `Copr`, `AptPpa`, `RepoFileUrl`, `ZypperUrl`).
- Learn: [Custom repository specifications](../learn/02-domain-and-identity.md#custom-repository-specifications).

### `FLATHUB_REPO_URL`
- Official Flathub `.flatpakrepo` HTTPS URL constant.
- Learn: [Custom repository specifications](../learn/02-domain-and-identity.md#custom-repository-specifications).

### `HostRepoCaps`
- Pure host capability summary (`primary`, `is_dnf5`, `has_flatpak`) driving validation and hints.
- Learn: [Custom repository specifications](../learn/02-domain-and-identity.md#custom-repository-specifications).

### `PlannedRepoCommand`
- Exact package-manager-native command (`program`, `args`, `needs_root`, `summary`, `refresh_target`) with `display_line()`.
- Learn: [Custom repository specifications](../learn/02-domain-and-identity.md#custom-repository-specifications).

### `RepoRefreshTarget`
- Indicates whether adding a repo should refresh `BaseCatalog` or `Flatpak`.
- Learn: [Custom repository specifications](../learn/02-domain-and-identity.md#custom-repository-specifications).

### `parse_custom_repo_spec`
- Validates raw user repo input against HTTPS, character, and host rules without shell interpolation.
- Learn: [Custom repository specifications](../learn/02-domain-and-identity.md#custom-repository-specifications).

### `plan_add_repo`
- Converts validated repo input into a [`PlannedRepoCommand`](#plannedrepocommand) for the current host.
- Learn: [Custom repository specifications](../learn/02-domain-and-identity.md#custom-repository-specifications).

### `repo_examples_for`
- Returns concise, distro-accurate input examples for the Add Custom Repository modal.
- Learn: [Custom repository specifications](../learn/02-domain-and-identity.md#custom-repository-specifications).

## Recovery hints

### `PACMAN_STALE_MIRROR_HINT`
- Actionable recovery message emitted for stale Arch sync databases / `404` package retrieval failures (never recommends partial upgrades).
- Learn: [Transactions, plans, and reconciliation](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).

### `detect_backend_from_command`
- Maps a package-manager command executable or label string (e.g. `/usr/bin/apt-get`, `dnf5`, `flatpak`) to its [`BackendId`](#backendid).
- Learn: [Canonical package identity](../learn/02-domain-and-identity.md#canonical-package-identity).

### `is_lock_error`
- Detects package-manager database/transaction lock contention lines across Arch, APT, DNF/RPM, zypper, and APK output.
- Learn: [Lock detection](../learn/03-execution-engine.md#lock-detection).

### `recovery_hint`
- Maps backend failure output to a safe, plain-English, backend-scoped recovery hint without recommending partial upgrades, lockfile deletion, or disabling signature checks.
- Learn: [Transactions, plans, and reconciliation](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).

## Terminal snapshot types

### `TermCell`
- Single grid cell containing character, display width, foreground/background color, and attributes.
- Learn: [Terminal snapshots](../learn/03-execution-engine.md#terminal-snapshots).

### `TermCellAttrs`
- Bit flags (`BOLD`, `FAINT`, `ITALIC`, `UNDERLINE`, `STRIKETHROUGH`, `BLINK`, `INVERSE`).
- Learn: [Terminal snapshots](../learn/03-execution-engine.md#terminal-snapshots).

### `TermColor`
- Terminal color representation (`Default`, `Indexed(u8)`, `Rgb(u8, u8, u8)`).
- Learn: [Terminal snapshots](../learn/03-execution-engine.md#terminal-snapshots).

### `TermCursor`
- Cursor row, column, and visibility flags inside a [`TermSnapshot`](#termsnapshot).
- Learn: [Terminal snapshots](../learn/03-execution-engine.md#terminal-snapshots).

### `TermSnapshot`
- Immutable, coalesced copy of the VT emulator grid plus scrollback metadata.
- Learn: [Terminal snapshots](../learn/03-execution-engine.md#terminal-snapshots).
