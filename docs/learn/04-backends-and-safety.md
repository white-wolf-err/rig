# Backends and Safety

`rig-backends` implements package-manager adapters on top of [Domain and identity](02-domain-and-identity.md) and [Execution engine](03-execution-engine.md).

## Transactions, plans, and reconciliation

**The problem.** Mutating packages blindly hides conflicts, accidentally removes protected system packages, and forces brittle log parsing to update UI state afterward.

**The concept.** Every mutation starts as a [`TxRequest`](../reference/rig-core.md#txrequest) classified by [`TxOp`](../reference/rig-core.md#txop). Dry-run planning computes a **Transaction Plan** ([`TxPlan`](../reference/rig-core.md#txplan)) listing installs, upgrades, removals, size deltas, warnings, and conflicts. Any user-facing failure converts through [`UserError`](../reference/rig-core.md#usererror) or [`BackendError`](../reference/rig-backends.md#backenderror).

After execution exits with status `0`, [`derive_applied_changes`](../reference/rig-backends.md#derive_applied_changes) emits typed **Applied Change** records ([`AppliedChange`](../reference/rig-core.md#appliedchange)) so the catalog updates cleanly without scanning stdout prefixes.

## Protected packages

**The problem.** Removing essential runtime packages or the running kernel renders a machine unbootable.

**The concept.** Every backend declares its **Protected Packages** (for example `pacman`, `base`, `libc`, `HoldPkg`, the running kernel, or core base snaps). [`read_os_release`](../reference/rig-backends.md#read_os_release) and [`parse_os_release`](../reference/rig-backends.md#parse_os_release) produce [`OsReleaseInfo`](../reference/rig-backends.md#osreleaseinfo); [`running_kernel_release`](../reference/rig-backends.md#running_kernel_release) and [`is_running_kernel_package`](../reference/rig-backends.md#is_running_kernel_package) detect the booted kernel across distros. Removing any protected package requires typing exact `CONFIRM`.

## Backend trait

**The problem.** Spreading distro conditionals across UI and runtime code multiplies bugs as new package managers are added.

**The concept.** The [`Backend`](../reference/rig-backends.md#backend) trait isolates every package manager behind one async contract covering [`BackendDetection`](../reference/rig-backends.md#backenddetection), [`BackendCaps`](../reference/rig-backends.md#backendcaps), [`BackendSnapshot`](../reference/rig-backends.md#backendsnapshot), [`CommandSpec`](../reference/rig-backends.md#commandspec), [`ExecOpts`](../reference/rig-backends.md#execopts), [`ValidationStatus`](../reference/rig-core.md#validationstatus), and [`ProgressExtractor`](../reference/rig-backends.md#progressextractor).

- [`QueryContext`](../reference/rig-backends.md#querycontext) deduplicates identical read commands within one sync via [`CachedCommandOutput`](../reference/rig-backends.md#cachedcommandoutput).
- [`BackendRegistry`](../reference/rig-backends.md#backendregistry) collects active backends for lookup and dispatch.

## Supported backends

`rig` ships eight backend modules. Verification status reflects live testing, never assumptions.

### Arch backend

[`ArchBackend`](../reference/rig-backends.md#archbackend) ([`ArchBackendConfig`](../reference/rig-backends.md#archbackendconfig)) wraps `pacman`, optional `expac`, `checkupdates`, and `pacman-conf` ([`PacmanConfInfo`](../reference/rig-backends.md#pacmanconfinfo)).

- **No partial upgrades:** refuses `pacman -Sy <pkg>`; installs use `-S --needed <repo/pkg>`, upgrades use full `-Syu`.
- **Authoritative state:** reads installed/update state from `pacman -Q` and `checkupdates`/`pacman -Qu`, ignoring `pacman -Sl` `[installed]` tags.
- **Parsers & extractor:** [`default_sync_source_stamps`](../reference/rig-backends.md#default_sync_source_stamps), [`parse_expac_sync_output`](../reference/rig-backends.md#parse_expac_sync_output), [`parse_pacman_sl_output`](../reference/rig-backends.md#parse_pacman_sl_output), [`parse_pacman_si_output`](../reference/rig-backends.md#parse_pacman_si_output), [`parse_pacman_info_detail`](../reference/rig-backends.md#parse_pacman_info_detail), [`parse_pacman_qi_metadata`](../reference/rig-backends.md#parse_pacman_qi_metadata), and [`PacmanProgressExtractor`](../reference/rig-backends.md#pacmanprogressextractor).
- Passes `--color never` under monochrome/`NO_COLOR` because `pacman` ignores `NO_COLOR`.

### AUR backend

[`AurBackend`](../reference/rig-backends.md#aurbackend) ([`AurBackendConfig`](../reference/rig-backends.md#aurbackendconfig)) wraps `paru` or `yay` ([`AurHelperKind`](../reference/rig-backends.md#aurhelperkind), [`AurHelperAvailability`](../reference/rig-backends.md#aurhelperavailability)) and runs unprivileged with askpass environment variables scrubbed.

- **Security:** [`validate_aur_pkg_name`](../reference/rig-backends.md#validate_aur_pkg_name) rejects traversal and flag-like names before `-Gp --` PKGBUILD fetches.
- **Lazy catalog:** [`load_aur_catalog_cached`](../reference/rig-backends.md#load_aur_catalog_cached) downloads [`AUR_META_URL`](../reference/rig-backends.md#aur_meta_url) with `ETag`/`304`, [`AUR_CACHE_FRESH_SECS`](../reference/rig-backends.md#aur_cache_fresh_secs), and [`AUR_CATALOG_CACHE_FILE`](../reference/rig-backends.md#aur_catalog_cache_file), reporting [`AurCatalogProgress`](../reference/rig-backends.md#aurcatalogprogress) and returning [`AurCatalogLoadResult`](../reference/rig-backends.md#aurcatalogloadresult).
- **Parsers & extractor:** [`parse_aur_meta_json_reader`](../reference/rig-backends.md#parse_aur_meta_json_reader), [`parse_http_headers`](../reference/rig-backends.md#parse_http_headers), [`classify_curl_error`](../reference/rig-backends.md#classify_curl_error), [`parse_aur_search_output`](../reference/rig-backends.md#parse_aur_search_output), and [`AurProgressExtractor`](../reference/rig-backends.md#aurprogressextractor).
- **Status:** read-only queries and 131k catalog verified; live AUR build/install PTY capture is unverified.

### APT backend

[`AptBackend`](../reference/rig-backends.md#aptbackend) ([`AptBackendConfig`](../reference/rig-backends.md#aptbackendconfig)) wraps `dpkg-query`, `apt-cache`, `apt-mark`, and `apt-get`.

- **Structured progress:** uses `APT::Status-Fd=3` over a private `0700`/`0600` FIFO fed to [`AptStatusFdExtractor`](../reference/rig-backends.md#aptstatusfdextractor) (monotonic, handles live `pmconffile:` prompts).
- **Helpers & parsers:** [`default_apt_source_stamps`](../reference/rig-backends.md#default_apt_source_stamps), [`parse_apt_cache_dumpavail`](../reference/rig-backends.md#parse_apt_cache_dumpavail), [`dedup_apt_sources`](../reference/rig-backends.md#dedup_apt_sources), [`parse_deb822_detail`](../reference/rig-backends.md#parse_deb822_detail), [`parse_apt_simulate_plan`](../reference/rig-backends.md#parse_apt_simulate_plan), [`parse_apt_phased_percent`](../reference/rig-backends.md#parse_apt_phased_percent), and [`apt_reboot_required`](../reference/rig-backends.md#apt_reboot_required).
- **Status:** verified live on Debian 13 and Ubuntu 26.04 (including non-root `sudo-rs`).

### DNF backend

[`DnfBackend`](../reference/rig-backends.md#dnfbackend) ([`DnfBackendConfig`](../reference/rig-backends.md#dnfbackendconfig)) supports both `dnf5` and `dnf4` ([`DnfFlavor`](../reference/rig-backends.md#dnfflavor)).

- **Parsers & extractor:** [`default_dnf_source_stamps`](../reference/rig-backends.md#default_dnf_source_stamps), [`parse_dnf_repoquery`](../reference/rig-backends.md#parse_dnf_repoquery), [`parse_dnf_check_update`](../reference/rig-backends.md#parse_dnf_check_update), [`parse_dnf_check_update_json`](../reference/rig-backends.md#parse_dnf_check_update_json), [`parse_dnf_info`](../reference/rig-backends.md#parse_dnf_info), [`parse_dnf_assumeno_plan`](../reference/rig-backends.md#parse_dnf_assumeno_plan), and honest indeterminate [`DnfProgressExtractor`](../reference/rig-backends.md#dnfprogressextractor).
- **Status:** verified live on Fedora (`dnf5`) and Rocky Linux 9 (`dnf4`).

### APK backend

[`ApkBackend`](../reference/rig-backends.md#apkbackend) ([`ApkBackendConfig`](../reference/rig-backends.md#apkbackendconfig)) targets Alpine `apk-tools 3.x`.

- **Parsers & extractor:** [`default_apk_source_stamps`](../reference/rig-backends.md#default_apk_source_stamps), [`split_apk_name_version`](../reference/rig-backends.md#split_apk_name_version), [`parse_apk_list_output`](../reference/rig-backends.md#parse_apk_list_output), [`parse_apk_upgradable_output`](../reference/rig-backends.md#parse_apk_upgradable_output), [`parse_apk_simulate_output`](../reference/rig-backends.md#parse_apk_simulate_output), [`parse_apk_info_output`](../reference/rig-backends.md#parse_apk_info_output), and [`ApkProgressExtractor`](../reference/rig-backends.md#apkprogressextractor).
- **Status:** verified live on Alpine Linux (`apk-tools 3.0.12`).

### Zypper backend

[`ZypperBackend`](../reference/rig-backends.md#zypperbackend) ([`ZypperBackendConfig`](../reference/rig-backends.md#zypperbackendconfig)) wraps openSUSE `zypper --xmlout` and handles exit codes `100`–`106`.

- **Parsers & extractor:** [`default_zypper_source_stamps`](../reference/rig-backends.md#default_zypper_source_stamps), [`parse_zypper_solvables_xml`](../reference/rig-backends.md#parse_zypper_solvables_xml), [`parse_zypper_updates_xml`](../reference/rig-backends.md#parse_zypper_updates_xml), [`parse_zypper_dry_run_xml`](../reference/rig-backends.md#parse_zypper_dry_run_xml), [`parse_zypper_info`](../reference/rig-backends.md#parse_zypper_info), and [`ZypperProgressExtractor`](../reference/rig-backends.md#zypperprogressextractor).
- **Status:** verified live on openSUSE Tumbleweed.

### Flatpak backend

[`FlatpakBackend`](../reference/rig-backends.md#flatpakbackend) ([`FlatpakBackendConfig`](../reference/rig-backends.md#flatpakbackendconfig)) preserves `system` and `user` scopes separately.

- **Lazy catalog:** [`load_flatpak_catalog_cached`](../reference/rig-backends.md#load_flatpak_catalog_cached) uses [`FLATPAK_CACHE_FRESH_SECS`](../reference/rig-backends.md#flatpak_cache_fresh_secs) and [`FLATPAK_CATALOG_CACHE_FILE`](../reference/rig-backends.md#flatpak_catalog_cache_file), emitting [`FlatpakCatalogProgress`](../reference/rig-backends.md#flatpakcatalogprogress) and returning [`FlatpakCatalogLoadResult`](../reference/rig-backends.md#flatpakcatalogloadresult).
- **Parsers & extractor:** [`default_flatpak_source_stamps`](../reference/rig-backends.md#default_flatpak_source_stamps), [`parse_flatpak_remotes_output`](../reference/rig-backends.md#parse_flatpak_remotes_output), [`parse_flatpak_list_output`](../reference/rig-backends.md#parse_flatpak_list_output), [`parse_flatpak_remote_ls_output`](../reference/rig-backends.md#parse_flatpak_remote_ls_output), [`parse_flatpak_search_output`](../reference/rig-backends.md#parse_flatpak_search_output), [`parse_flatpak_remote_info_detail`](../reference/rig-backends.md#parse_flatpak_remote_info_detail), [`classify_flatpak_error`](../reference/rig-backends.md#classify_flatpak_error), and [`FlatpakProgressExtractor`](../reference/rig-backends.md#flatpakprogressextractor).
- **Status:** listing, lazy catalog, and completions verified; live Flatpak install mutation is unverified.

### Snap backend

[`SnapBackend`](../reference/rig-backends.md#snapbackend) ([`SnapBackendConfig`](../reference/rig-backends.md#snapbackendconfig)) wraps `snap` with classic confinement detection (`--classic` warning) and [`is_protected_snap_package`](../reference/rig-backends.md#is_protected_snap_package).

- **Parsers & extractor:** [`parse_snap_list_output`](../reference/rig-backends.md#parse_snap_list_output), [`parse_snap_refresh_list_output`](../reference/rig-backends.md#parse_snap_refresh_list_output), [`parse_snap_find_output`](../reference/rig-backends.md#parse_snap_find_output) (skips preamble lines for bare `snap find` featured browsing), [`parse_snap_info`](../reference/rig-backends.md#parse_snap_info) returning [`SnapInfoParsed`](../reference/rig-backends.md#snapinfoparsed), and indeterminate [`SnapProgressExtractor`](../reference/rig-backends.md#snapprogressextractor).
- **Status:** unit-tested against documented CLI output; live `snapd` PTY capture is unverified.

Next: [Caches and operations](05-caches-and-operations.md).
