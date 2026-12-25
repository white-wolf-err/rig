# Domain and Identity

Every crate in `rig` speaks the pure vocabulary defined in `rig-core`. Because `rig-core` has zero I/O and zero async dependencies, every invariant below is testable deterministically.

## Canonical package identity

**The problem.** Identifying packages only by name collapses `extra/ripgrep` with `aur/ripgrep-git`, merges `fedora/audit-libs` with `updates/audit-libs`, and erases the distinction between Flatpak system and user installations.

**The concept.** A **Package Key** identifies every package by four fields: ([`BackendId`](../reference/rig-core.md#backendid), `repo`, [`PkgScope`](../reference/rig-core.md#pkgscope), `name`), stored in [`PkgKey`](../reference/rig-core.md#pkgkey). A [`PkgId`](../reference/rig-core.md#pkgid) wraps a compact identifier string.

**The concept working.**

```rust
use rig_core::{BackendId, PkgKey, PkgScope};

let system_app = PkgKey::new(BackendId::Flatpak, "flathub", PkgScope::System, "org.mozilla.firefox");
let user_app = PkgKey::new(BackendId::Flatpak, "flathub", PkgScope::User, "org.mozilla.firefox");
assert_ne!(system_app, user_app);
```

**What it unlocks.** Catalogs, queues, detail caches, updates, and post-transaction reconciliation all key on [`PkgKey`](../reference/rig-core.md#pkgkey).

## Catalogs

**The problem.** Package managers return installed state, available packages, and upgrade candidates from separate commands. Merging those annotations carelessly (such as trusting `pacman -Sl` `[installed]` tags) produces stale counts and duplicate rows.

**The concept.** A **Catalog** ([`Catalog`](../reference/rig-core.md#catalog)) holds every [`Package`](../reference/rig-core.md#package) record plus computed [`RepoSummary`](../reference/rig-core.md#reposummary) counts. [`InstalledEntry`](../reference/rig-core.md#installedentry) carries authoritative local state merged via [`reconcile_installed`](../reference/rig-core.md#reconcile_installed). Extended metadata loads lazily into [`PkgDetail`](../reference/rig-core.md#pkgdetail).

**The concept working.** Calling [`reconcile_installed`](../reference/rig-core.md#reconcile_installed) marks matching entries installed, clears stale `foreign` and `has_update` flags when appropriate, and leaves unrelated repos untouched.

**What it unlocks.** Search filtering in [TUI and theming](06-tui-and-theming.md) and atomic caching in [Caches and operations](05-caches-and-operations.md).

## Byte sizes

**The problem.** Package managers mix binary IEC units (`MiB`, `GiB`) and decimal SI units (`MB`, `GB`), and rounding overflows at unit boundaries.

**The concept.** [`ByteSize`](../reference/rig-core.md#bytesize) stores exact integer bytes. [`parse_bytes`](../reference/rig-core.md#parse_bytes) distinguishes SI and IEC units and returns [`ParseBytesError`](../reference/rig-core.md#parsebyteserror) on invalid input. [`format_bytes_iec`](../reference/rig-core.md#format_bytes_iec) formats binary sizes for detail panes and summaries, while [`format_bytes_compact`](../reference/rig-core.md#format_bytes_compact) formats tight table columns.

**The concept working.**

```rust
use rig_core::{ByteSize, format_bytes_iec, parse_bytes};

let parsed = parse_bytes("50MiB").unwrap();
assert_eq!(parsed, ByteSize(52_428_800));
assert_eq!(format_bytes_iec(parsed), "50.0 MiB");
```

**What it unlocks.** Size filters inside the Query AST and honest queue/plan totals.

## Query AST

**The problem.** Free-text search alone cannot answer questions like "show orphaned packages larger than 50 MiB outside `aur`", and silently ignoring malformed filters lies to the user.

**The concept.** The **Query AST** ([`QueryAst`](../reference/rig-core.md#queryast)) is produced by [`parse_query`](../reference/rig-core.md#parse_query). It separates free-text tokens (including quoted phrases) from structured [`FilterTerm`](../reference/rig-core.md#filterterm) predicates covering `repo:`, `is:` ([`StatusFilter`](../reference/rig-core.md#statusfilter)), `source:`, and `size:` ([`SizeFilter`](../reference/rig-core.md#sizefilter) with [`SizeCmp`](../reference/rig-core.md#sizecmp)), each negatable with `-`. Invalid syntax yields a [`QueryDiagnostic`](../reference/rig-core.md#querydiagnostic) instead of silently pretending a filter ran.

**The concept working.**

```rust
use rig_core::parse_query;

let ast = parse_query("repo:extra size:>50MiB -is:orphan firefox");
assert!(ast.diagnostics.is_empty());
assert_eq!(ast.free_text, vec!["firefox"]);
```

**What it unlocks.** The search bar diagnostics and `nucleo` matcher described in [TUI and theming](06-tui-and-theming.md#search-engine).

## Configuration types

**The problem.** Passing raw strings or environment reads through UI logic makes behavior unpredictable and impossible to test offline.

**The concept.** [`Config`](../reference/rig-core.md#config) models `$XDG_CONFIG_HOME/rig/config.toml` across `[general]` (`rig_core::config::GeneralConfig`), `[search]` ([`SearchConfig`](../reference/rig-core.md#searchconfig)), and `[keys]`. Enum fields lock down valid values: [`Tab`](../reference/rig-core.md#tab), [`ThemeId`](../reference/rig-core.md#themeid), [`ColorMode`](../reference/rig-core.md#colormode), [`IconMode`](../reference/rig-core.md#iconmode), [`EscalatorMode`](../reference/rig-core.md#escalatormode), [`AskpassMode`](../reference/rig-core.md#askpassmode), [`AurHelperMode`](../reference/rig-core.md#aurhelpermode), `rig_core::config::ExecMode`, and [`MissingSourceKind`](../reference/rig-core.md#missingsourcekind). Every field and default is documented in [Configuration Reference](../reference/config.md).

**What it unlocks.** Live config reloading and the Settings menu in [TUI and theming](06-tui-and-theming.md#tea-loop).

## Custom repository specifications

**The problem.** Asking users to add a third-party repository by running arbitrary shell strings or piping `curl | sh` bypasses safety and breaks across package managers.

**The concept.** [`HostRepoCaps`](../reference/rig-core.md#hostrepocaps) describes the host's primary backend and Flatpak availability. [`parse_custom_repo_spec`](../reference/rig-core.md#parse_custom_repo_spec) turns user text into a validated [`CustomRepoSpec`](../reference/rig-core.md#customrepospec), and [`plan_add_repo`](../reference/rig-core.md#plan_add_repo) produces a [`PlannedRepoCommand`](../reference/rig-core.md#plannedrepocommand) with exact `program`, `args`, `needs_root`, and [`RepoRefreshTarget`](../reference/rig-core.md#reporefreshtarget). [`FLATHUB_REPO_URL`](../reference/rig-core.md#flathub_repo_url) defines the official Flathub URL, and [`repo_examples_for`](../reference/rig-core.md#repo_examples_for) supplies distro-accurate modal hints.

```rust
use rig_core::{BackendId, HostRepoCaps, plan_add_repo};

let caps = HostRepoCaps {
    primary: Some(BackendId::Dnf),
    is_dnf5: true,
    has_flatpak: true,
};
let cmd = plan_add_repo("copr:atim/starship", &caps).unwrap();
assert_eq!(cmd.program, "dnf5");
assert_eq!(cmd.args, vec!["copr", "enable", "-y", "atim/starship"]);
```

**What it unlocks.** Safe, live-previewed repository onboarding in [Add a custom repository](../guides/add-a-custom-repo.md).

Next: [Execution engine](03-execution-engine.md).
