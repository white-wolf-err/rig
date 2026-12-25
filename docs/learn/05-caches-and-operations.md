# Caches and Operations

This chapter explains how `rig` starts fast without stale data, handles crashes, completes package names offline, and leaves the terminal clean on exit or panic. It builds on [Domain and identity](02-domain-and-identity.md) and [Backends and safety](04-backends-and-safety.md).

## `RIGCAT02` caches

**The problem.** Re-running package manager queries on every launch adds seconds to startup, while TTL-based caches either go stale right after an upgrade or refresh needlessly when nothing changed.

**The concept.** `rig-backends` writes `rkyv` catalog snapshots prefixed with a 32-byte aligned header ([`CACHE_MAGIC`](../reference/rig-backends.md#cache_magic) = `RIGCAT02`, [`CACHE_SCHEMA_VERSION`](../reference/rig-backends.md#cache_schema_version), arch/endian tag, length, flags, and SIMD CRC32) modeled by [`CacheHeader`](../reference/rig-backends.md#cacheheader).

Invalidation uses **Source Stamps** ([`SourceStamp`](../reference/rig-backends.md#sourcestamp)) — real paths, sizes, mtimes, and entry counts of distro databases (`/var/lib/pacman/sync/*.db`, `local/*/desc`, `/etc/pacman.conf`, `/var/lib/apt/lists/*`, `/var/lib/dpkg/status`, `rpmdb.sqlite*`, etc.).

- [`write_catalog_atomic`](../reference/rig-backends.md#write_catalog_atomic) writes a `0600` temp file in the same directory, calls `sync_all()`, and atomically renames it into place.
- [`load_catalog_validated`](../reference/rig-backends.md#load_catalog_validated) returns [`CacheReadOutcome`](../reference/rig-backends.md#cachereadoutcome) containing either [`CachedCatalog`](../reference/rig-backends.md#cachedcatalog) or a typed [`CacheMissReason`](../reference/rig-backends.md#cachemissreason).
- [`with_validated_archive`](../reference/rig-backends.md#with_validated_archive) and [`with_validated_archive_allow_stale`](../reference/rig-backends.md#with_validated_archive_allow_stale) always validate via `rkyv::access` (`bytecheck`) — never `access_unchecked`.

<details>
<summary>Aside: Measured cache load latency</summary>

On the development laptop (`--release`, `crc32fast`), loading a 100k-package cache takes `16.59 ms` validated and `8.39 ms` zero-copy.

</details>

**What it unlocks.** Instant first-frame startup and zero-network shell completion.

## Lazy catalogs

**The problem.** Downloading the full 131k-package AUR index or listing every Flatpak remote app during startup delays users who only touch official repositories.

**The concept.** A **Lazy Catalog** stays `Idle` until the user enters its filter chip on the `Install` tab (or explicitly passes `--aur` / `--all`).

- **AUR:** stored at `aur-catalog.rkyv` with HTTP `ETag`/`304` revalidation and stale-cache fallback when offline.
- **Flatpak:** stored at `flatpak-catalog.rkyv` preserving `system` and `user` scopes with `--cached` fast path and offline fallback.
- **Snap:** bare `snap find` runs automatically when entering the `Snap` chip to load real featured Snap Store packages, cached in memory for the session (`r` refreshes live).

## History, crash recovery, and logging

- **`history.jsonl`** records UTC-timestamped transactions (`timestamp_secs`, `action`, `packages`, `exit_code`, `success`), displayed via [`rig history`](../reference/cli.md#history).
- **`active_run.json`** marks an in-flight transaction across both CLI and TUI so a subsequent launch warns honestly if a previous process died mid-run.
- **`rig.log`** is written with `0600` permissions (`O_NOFOLLOW`) and rotates when exceeding 5 MiB. Logs never write to stdout/stderr while the TUI owns the screen.

## Fast cache-only completions

[`rig __complete`](../reference/cli.md#__complete) skips Tokio initialization, tracing setup, locks, and network calls. It streams validated `catalog-<distro>.rkyv`, `aur-catalog.rkyv`, and `flatpak-catalog.rkyv` files directly via [`with_validated_archive_allow_stale`](../reference/rig-backends.md#with_validated_archive_allow_stale) with no 200-item truncation for remote-backed scopes, keeping `remove` and `files` strictly installed-only.

## Terminal hygiene and `panic = "abort"`

Release builds set `panic = "abort"`, which skips `Drop` guards during a panic. Before entering the alternate screen, `rig` installs a custom panic hook (`terminal_guard`) that writes `EndSynchronizedUpdate`, `OSC 9;4;0` (clear terminal progress bar), disables bracketed paste and mouse capture, leaves the alternate screen, shows the cursor, and disables raw mode.

Next: [TUI and theming](06-tui-and-theming.md).
