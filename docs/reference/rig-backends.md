# `rig-backends` Exports Reference

Hand-written entry for every public export in `crates/rig-backends/src/lib.rs` (`#![forbid(unsafe_code)]`).

## Core trait & registry

### `Backend`
- Async package-manager trait covering detection, sync, inspect, dry-run planning, command generation, locks, protection, and progress extraction.
- Learn: [Backend trait](../learn/04-backends-and-safety.md#backend-trait).

### `BackendCaps`
- Capability flags (`has_status_fd`, `supports_aur`, `supports_dry_run_solver`).
- Learn: [Backend trait](../learn/04-backends-and-safety.md#backend-trait).

### `BackendDetection`
- Probe result reporting backend availability and version string.
- Learn: [Backend trait](../learn/04-backends-and-safety.md#backend-trait).

### `BackendError`
- Structured error returned by backend operations (including cancellation and command failures).
- Learn: [Transactions, plans, and reconciliation](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).

### `BackendRegistry`
- Container of active [`Backend`](#backend) instances for lookup and listing.
- Learn: [Backend trait](../learn/04-backends-and-safety.md#backend-trait).

### `BackendSnapshot`
- Package list returned by one backend sync pass.
- Learn: [Backend trait](../learn/04-backends-and-safety.md#backend-trait).

### `CachedCommandOutput`
- Deduplicated stdout/stderr/status result cached inside [`QueryContext`](#querycontext).
- Learn: [Backend trait](../learn/04-backends-and-safety.md#backend-trait).

### `CommandSpec`
- Pure command description (`program`, `args`, `env`, `needs_root`).
- Learn: [Backend trait](../learn/04-backends-and-safety.md#backend-trait).

### `ExecOpts`
- Execution options passed into `build_tx_command` / `build_tx_commands`.
- Learn: [Backend trait](../learn/04-backends-and-safety.md#backend-trait).

### `ProgressExtractor`
- Trait observing screen lines or snapshots to update `ProgressState` monotonically.
- Learn: [Backend trait](../learn/04-backends-and-safety.md#backend-trait), [Progress signals and honesty](../learn/03-execution-engine.md#progress-signals-and-honesty).

### `QueryContext`
- Per-sync deduplication map ensuring identical read commands run at most once.
- Learn: [Backend trait](../learn/04-backends-and-safety.md#backend-trait).

### `TxPlan`
- Re-exported dry-run transaction plan type from `rig-core`.
- Learn: [Transactions, plans, and reconciliation](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).

### `TxRequest`
- Re-exported transaction request type from `rig-core`.
- Learn: [Transactions, plans, and reconciliation](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).

### `derive_applied_changes`
- Emits typed `AppliedChange` records strictly when transaction exit code is `0`.
- Learn: [Transactions, plans, and reconciliation](../learn/04-backends-and-safety.md#transactions-plans-and-reconciliation).

## Cache (`RIGCAT02`)

### `CACHE_MAGIC`
- 8-byte header magic (`RIGCAT02`).
- Learn: [`RIGCAT02` caches](../learn/05-caches-and-operations.md#rigcat02-caches).

### `CACHE_SCHEMA_VERSION`
- Schema version checked before accessing archived payloads.
- Learn: [`RIGCAT02` caches](../learn/05-caches-and-operations.md#rigcat02-caches).

### `CacheHeader`
- 32-byte aligned header containing magic, schema version, arch/endian tag, length, flags, and CRC32.
- Learn: [`RIGCAT02` caches](../learn/05-caches-and-operations.md#rigcat02-caches).

### `CacheMissReason`
- Reason a cache lookup missed (`Missing`, `Corrupt`, `SchemaMismatch`, `StampChanged`, etc.).
- Learn: [`RIGCAT02` caches](../learn/05-caches-and-operations.md#rigcat02-caches).

### `CacheReadOutcome`
- Outcome returned by [`load_catalog_validated`](#load_catalog_validated).
- Learn: [`RIGCAT02` caches](../learn/05-caches-and-operations.md#rigcat02-caches).

### `CachedCatalog`
- Serializable catalog wrapper pairing `Catalog` with its [`SourceStamp`](#sourcestamp) list.
- Learn: [`RIGCAT02` caches](../learn/05-caches-and-operations.md#rigcat02-caches).

### `SourceStamp`
- Filesystem metadata fingerprint (path, size, mtime, entry count) invalidating caches without TTLs.
- Learn: [`RIGCAT02` caches](../learn/05-caches-and-operations.md#rigcat02-caches).

### `load_catalog_validated`
- Validates header, CRC32, `rkyv::access` (`bytecheck`), and source stamps before returning a catalog.
- Learn: [`RIGCAT02` caches](../learn/05-caches-and-operations.md#rigcat02-caches).

### `with_validated_archive`
- Zero-copy validated access requiring matching source stamps.
- Learn: [`RIGCAT02` caches](../learn/05-caches-and-operations.md#rigcat02-caches).

### `with_validated_archive_allow_stale`
- Zero-copy validated access allowing changed stamps (used for offline fallbacks and fast completions).
- Learn: [`RIGCAT02` caches](../learn/05-caches-and-operations.md#rigcat02-caches), [Fast cache-only completions](../learn/05-caches-and-operations.md#fast-cache-only-completions).

### `write_catalog_atomic`
- Writes a `0600` temp file in the target directory, calls `sync_all()`, and atomically renames it into place.
- Learn: [`RIGCAT02` caches](../learn/05-caches-and-operations.md#rigcat02-caches).

## Host utilities

### `OsReleaseInfo`
- Parsed `/etc/os-release` fields with family matching helpers.
- Learn: [Protected packages](../learn/04-backends-and-safety.md#protected-packages).

### `is_running_kernel_package`
- Returns `true` when a package matches the booted kernel release.
- Learn: [Protected packages](../learn/04-backends-and-safety.md#protected-packages).

### `parse_os_release`
- Parses `/etc/os-release` contents into [`OsReleaseInfo`](#osreleaseinfo).
- Learn: [Protected packages](../learn/04-backends-and-safety.md#protected-packages).

### `read_os_release`
- Reads and parses an `os-release` file path.
- Learn: [Protected packages](../learn/04-backends-and-safety.md#protected-packages).

### `running_kernel_release`
- Returns the host's running kernel release string.
- Learn: [Protected packages](../learn/04-backends-and-safety.md#protected-packages).

## Arch (`pacman`)

### `ArchBackend`
- Arch/CachyOS `pacman` backend preventing partial upgrades and honoring `--color never`.
- Learn: [Arch backend](../learn/04-backends-and-safety.md#arch-backend).

### `ArchBackendConfig`
- Binary and path configuration for [`ArchBackend`](#archbackend).
- Learn: [Arch backend](../learn/04-backends-and-safety.md#arch-backend).

### `PacmanConfInfo`
- Parsed `pacman-conf` fields (`DBPath`, `HoldPkg`, `IgnorePkg`, `DownloadUser`).
- Learn: [Arch backend](../learn/04-backends-and-safety.md#arch-backend).

### `PacmanProgressExtractor`
- Tracks single/multi-package and hook lines from `pacman` screen output.
- Learn: [Arch backend](../learn/04-backends-and-safety.md#arch-backend).

### `default_sync_source_stamps`
- Returns Arch sync/local database and `/etc/pacman.conf` source stamps.
- Learn: [Arch backend](../learn/04-backends-and-safety.md#arch-backend).

### `parse_expac_sync_output`
- Parses fast `expac` sync repo metadata lines.
- Learn: [Arch backend](../learn/04-backends-and-safety.md#arch-backend).

### `parse_pacman_info_detail`
- Parses `pacman -Si` / `-Qi` output into `PkgDetail`.
- Learn: [Arch backend](../learn/04-backends-and-safety.md#arch-backend).

### `parse_pacman_qi_metadata`
- Parses installed metadata from `pacman -Qi`.
- Learn: [Arch backend](../learn/04-backends-and-safety.md#arch-backend).

### `parse_pacman_si_output`
- Parses fallback sync records from `pacman -Si`.
- Learn: [Arch backend](../learn/04-backends-and-safety.md#arch-backend).

### `parse_pacman_sl_output`
- Parses `pacman -Sl` repo rows while ignoring `[installed]` annotations.
- Learn: [Arch backend](../learn/04-backends-and-safety.md#arch-backend).

## AUR (`paru` / `yay`)

### `AUR_CACHE_FRESH_SECS`
- Freshness window before revalidating `aur-catalog.rkyv` with `ETag`.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `AUR_CATALOG_CACHE_FILE`
- Filename constant (`aur-catalog.rkyv`).
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `AUR_META_URL`
- Official AUR compressed package metadata endpoint URL.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `AurBackend`
- Unprivileged AUR helper backend with scrubbed askpass env and `PKGBUILD` fetch support.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `AurBackendConfig`
- Configuration holding helper path and kind for [`AurBackend`](#aurbackend).
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `AurCatalogLoadResult`
- Result of [`load_aur_catalog_cached`](#load_aur_catalog_cached) (packages, stale flag, offline reason).
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `AurCatalogProgress`
- Progress event emitted while downloading/indexing `aur-catalog.rkyv`.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `AurHelperAvailability`
- Flags reporting installed `paru` and `yay` binaries.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `AurHelperKind`
- Detected helper binary (`Paru` or `Yay`).
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `AurProgressExtractor`
- Progress extractor delegating cleanly for helper output.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `classify_curl_error`
- Maps `curl` exit codes and stderr into concise user messages.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `load_aur_catalog_cached`
- Loads `aur-catalog.rkyv` with HTTP `ETag`/`304`, real byte progress, and stale offline fallback (24h TTL).
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `load_aur_catalog_cached_with_ttl`
- Same as [`load_aur_catalog_cached`](#load_aur_catalog_cached) with a caller-configured `max_age_secs` freshness window.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `parse_aur_meta_json_reader`
- Streams AUR package metadata JSON into `Package` records.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `parse_aur_search_output`
- Parses `paru`/`yay -Ssa` search output.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `parse_http_headers`
- Extracts `ETag` and `Content-Length` headers from `curl` response dumps.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

### `validate_aur_pkg_name`
- Rejects traversal, slashes, empty strings, and flag-like AUR package names.
- Learn: [AUR backend](../learn/04-backends-and-safety.md#aur-backend).

## APT (`apt-get` / `dpkg`)

### `AptBackend`
- Debian/Ubuntu backend with `APT::Status-Fd=3` FIFO progress and `fcntl(F_GETLK)` locks.
- Learn: [APT backend](../learn/04-backends-and-safety.md#apt-backend).

### `AptBackendConfig`
- Binary configuration for [`AptBackend`](#aptbackend).
- Learn: [APT backend](../learn/04-backends-and-safety.md#apt-backend).

### `AptStatusFdExtractor`
- Monotonic parser consuming `dlstatus:`, `pmstatus:`, `pmerror:`, and `pmconffile:` lines.
- Learn: [APT backend](../learn/04-backends-and-safety.md#apt-backend).

### `apt_reboot_required`
- Checks `/var/run/reboot-required` honestly.
- Learn: [APT backend](../learn/04-backends-and-safety.md#apt-backend).

### `dedup_apt_sources`
- Collapses duplicate APT source rows across non-adjacent entries.
- Learn: [APT backend](../learn/04-backends-and-safety.md#apt-backend).

### `default_apt_source_stamps`
- Returns APT lists, `dpkg/status`, `extended_states`, `.sources`, and `preferences.d` stamps.
- Learn: [APT backend](../learn/04-backends-and-safety.md#apt-backend).

### `parse_apt_cache_dumpavail`
- Parses `apt-cache dumpavail` into available packages.
- Learn: [APT backend](../learn/04-backends-and-safety.md#apt-backend).

### `parse_apt_phased_percent`
- Extracts Ubuntu phased-update percentages from APT output.
- Learn: [APT backend](../learn/04-backends-and-safety.md#apt-backend).

### `parse_apt_simulate_plan`
- Parses `apt-get -s` dry-run output into a `TxPlan`.
- Learn: [APT backend](../learn/04-backends-and-safety.md#apt-backend).

### `parse_deb822_detail`
- Parses deb822 package metadata into `PkgDetail`.
- Learn: [APT backend](../learn/04-backends-and-safety.md#apt-backend).

## DNF (`dnf5` / `dnf4`)

### `DnfBackend`
- Fedora/Rocky/RHEL backend supporting both `dnf5` and `dnf4`.
- Learn: [DNF backend](../learn/04-backends-and-safety.md#dnf-backend).

### `DnfBackendConfig`
- Binary and flavor configuration for [`DnfBackend`](#dnfbackend).
- Learn: [DNF backend](../learn/04-backends-and-safety.md#dnf-backend).

### `DnfFlavor`
- Detected CLI flavor (`Dnf5` or `Dnf4`).
- Learn: [DNF backend](../learn/04-backends-and-safety.md#dnf-backend).

### `DnfProgressExtractor`
- Honest indeterminate progress extractor for `dnf` CLI output.
- Learn: [DNF backend](../learn/04-backends-and-safety.md#dnf-backend).

### `default_dnf_source_stamps`
- Returns RPM database (`rpmdb.sqlite*`) and repo metadata stamps.
- Learn: [DNF backend](../learn/04-backends-and-safety.md#dnf-backend).

### `parse_dnf_assumeno_plan`
- Parses native `--assumeno` solver output and stderr conflicts into a `TxPlan`.
- Learn: [DNF backend](../learn/04-backends-and-safety.md#dnf-backend).

### `parse_dnf_check_update`
- Parses plain-text `dnf check-update` rows.
- Learn: [DNF backend](../learn/04-backends-and-safety.md#dnf-backend).

### `parse_dnf_check_update_json`
- Parses `dnf5 check-upgrade --json` output.
- Learn: [DNF backend](../learn/04-backends-and-safety.md#dnf-backend).

### `parse_dnf_info`
- Parses header-aware `dnf info` output into `PkgDetail`.
- Learn: [DNF backend](../learn/04-backends-and-safety.md#dnf-backend).

### `parse_dnf_repoquery`
- Parses `dnf repoquery` rows preserving distinct repos and EVRs.
- Learn: [DNF backend](../learn/04-backends-and-safety.md#dnf-backend).

## APK (`apk-tools 3.x`)

### `ApkBackend`
- Alpine Linux `apk-tools 3.x` backend.
- Learn: [APK backend](../learn/04-backends-and-safety.md#apk-backend).

### `ApkBackendConfig`
- Binary configuration for [`ApkBackend`](#apkbackend).
- Learn: [APK backend](../learn/04-backends-and-safety.md#apk-backend).

### `ApkProgressExtractor`
- Honest indeterminate progress extractor for `apk`.
- Learn: [APK backend](../learn/04-backends-and-safety.md#apk-backend).

### `default_apk_source_stamps`
- Returns Alpine installed database and repositories stamps.
- Learn: [APK backend](../learn/04-backends-and-safety.md#apk-backend).

### `parse_apk_info_output`
- Parses `apk info` into `PkgDetail`.
- Learn: [APK backend](../learn/04-backends-and-safety.md#apk-backend).

### `parse_apk_list_output`
- Parses `apk list` rows.
- Learn: [APK backend](../learn/04-backends-and-safety.md#apk-backend).

### `parse_apk_simulate_output`
- Parses `apk add/del --simulate` dry-run output into a `TxPlan`.
- Learn: [APK backend](../learn/04-backends-and-safety.md#apk-backend).

### `parse_apk_upgradable_output`
- Parses upgradable Alpine packages.
- Learn: [APK backend](../learn/04-backends-and-safety.md#apk-backend).

### `split_apk_name_version`
- Splits `<name>-<version>` Alpine tokens accurately.
- Learn: [APK backend](../learn/04-backends-and-safety.md#apk-backend).

## Zypper (openSUSE)

### `ZypperBackend`
- openSUSE backend using `--xmlout` dry-run byte totals and exit codes `100`–`106`.
- Learn: [Zypper backend](../learn/04-backends-and-safety.md#zypper-backend).

### `ZypperBackendConfig`
- Binary configuration for [`ZypperBackend`](#zypperbackend).
- Learn: [Zypper backend](../learn/04-backends-and-safety.md#zypper-backend).

### `ZypperProgressExtractor`
- Honest indeterminate progress extractor for `zypper`.
- Learn: [Zypper backend](../learn/04-backends-and-safety.md#zypper-backend).

### `default_zypper_source_stamps`
- Returns openSUSE repo and RPM database stamps.
- Learn: [Zypper backend](../learn/04-backends-and-safety.md#zypper-backend).

### `parse_zypper_dry_run_xml`
- Parses `--xmlout` `<install-summary>` dry-run output and byte totals.
- Learn: [Zypper backend](../learn/04-backends-and-safety.md#zypper-backend).

### `parse_zypper_info`
- Parses `zypper info` output into `PkgDetail`.
- Learn: [Zypper backend](../learn/04-backends-and-safety.md#zypper-backend).

### `parse_zypper_solvables_xml`
- Parses searchable/installed solvables from `zypper --xmlout`.
- Learn: [Zypper backend](../learn/04-backends-and-safety.md#zypper-backend).

### `parse_zypper_updates_xml`
- Parses pending updates from `zypper lu --xmlout`.
- Learn: [Zypper backend](../learn/04-backends-and-safety.md#zypper-backend).

## Flatpak

### `FLATPAK_CACHE_FRESH_SECS`
- Freshness window before refreshing `flatpak-catalog.rkyv`.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `FLATPAK_CATALOG_CACHE_FILE`
- Filename constant (`flatpak-catalog.rkyv`).
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `FlatpakBackend`
- Flatpak backend keeping `system` and `user` scopes distinct.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `FlatpakBackendConfig`
- Binary configuration for [`FlatpakBackend`](#flatpakbackend).
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `FlatpakCatalogLoadResult`
- Result of [`load_flatpak_catalog_cached`](#load_flatpak_catalog_cached).
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `FlatpakCatalogProgress`
- Progress event emitted while fetching remote Flatpak catalogs.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `FlatpakProgressExtractor`
- Progress extractor for `flatpak` output.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `classify_flatpak_error`
- Maps `flatpak` stderr (such as missing remotes) into clear user messages.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `default_flatpak_source_stamps`
- Returns system and user Flatpak installation stamps.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `load_flatpak_catalog_cached`
- Loads `flatpak-catalog.rkyv` with `--cached` fast path, live refresh, and offline fallback (24h TTL).
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `load_flatpak_catalog_cached_with_ttl`
- Same as [`load_flatpak_catalog_cached`](#load_flatpak_catalog_cached) with a caller-configured `max_age_secs` freshness window.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `parse_flatpak_list_output`
- Parses installed Flatpak rows preserving scope.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `parse_flatpak_remote_info_detail`
- Parses `flatpak remote-info` into `PkgDetail`.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `parse_flatpak_remote_ls_output`
- Parses `flatpak remote-ls` rows preserving scope and remote.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `parse_flatpak_remotes_output`
- Parses configured Flatpak remotes and scopes.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

### `parse_flatpak_search_output`
- Parses `flatpak search` hits.
- Learn: [Flatpak backend](../learn/04-backends-and-safety.md#flatpak-backend).

## Snap (`snapd`)

### `SnapBackend`
- Optional Snap backend supporting featured browse, search, confinement warnings, and protected base snaps.
- Learn: [Snap backend](../learn/04-backends-and-safety.md#snap-backend).

### `SnapBackendConfig`
- Binary configuration for [`SnapBackend`](#snapbackend).
- Learn: [Snap backend](../learn/04-backends-and-safety.md#snap-backend).

### `SnapInfoParsed`
- Parsed `snap info` bundle holding `PkgDetail`, confinement, tracking channel, and installed version.
- Learn: [Snap backend](../learn/04-backends-and-safety.md#snap-backend).

### `SnapProgressExtractor`
- Honest indeterminate progress extractor for `snap` CLI output.
- Learn: [Snap backend](../learn/04-backends-and-safety.md#snap-backend).

### `is_protected_snap_package`
- Returns `true` for essential runtime snaps (`snapd`, `core*`, `bare`).
- Learn: [Snap backend](../learn/04-backends-and-safety.md#snap-backend).

### `parse_snap_find_output`
- Parses `snap find [query]` output, skipping preamble lines emitted by bare `snap find`.
- Learn: [Snap backend](../learn/04-backends-and-safety.md#snap-backend).

### `parse_snap_info`
- Parses `snap info` metadata into [`SnapInfoParsed`](#snapinfoparsed).
- Learn: [Snap backend](../learn/04-backends-and-safety.md#snap-backend).

### `parse_snap_list_output`
- Parses installed snaps from `snap list`.
- Learn: [Snap backend](../learn/04-backends-and-safety.md#snap-backend).

### `parse_snap_refresh_list_output`
- Parses 5- and 6-column `snap refresh --list` output into `name -> version`.
- Learn: [Snap backend](../learn/04-backends-and-safety.md#snap-backend).
