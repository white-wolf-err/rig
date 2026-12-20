# Privileged Command Audit Log (`sudo`)

This file maintains an append-only history of every `sudo` command executed on the host during sandboxed verification of `rig-rs`.

## Policy
- Keep host `sudo` usage strictly minimal (sandbox and audit tooling only).
- **Never** run `pacman -Sy <pkg>` on Arch/CachyOS.
- Perform all `rig` install/remove/upgrade mutation testing and PTY fixture recording inside **throwaway rootless `podman` containers**, not on the host package database.
- Raw machine-readable entries are appended alongside this file in [sudo-history.jsonl](sudo-history.jsonl).

## History

| # | Timestamp (UTC) | Exact Command | Purpose | Exit | Rollback / Notes |
|---|---|---|---|---|---|
| 1 | `2026-12-20T09:30:00Z` | `sudo -n true` | Check whether temporary non-interactive `sudo` access is active | 0 | Read-only probe |
| 2 | `2026-12-20T09:30:41Z` (logged in `sudo-history.jsonl`) | `sudo -n pacman -S --needed --noconfirm podman crun cargo-deny cargo-audit` | Install rootless podman sandbox runtime (`podman 6.2.1`, `crun 1.32`, `passt`, `netavark`, etc., 14 pkgs / 41.58 MiB download) and Cargo security gates (`cargo-deny 0.22.3`, `cargo-audit 0.23.0`). Snapper pre `238` / post `239` created. | 0 | Rollback: `sudo pacman -Rns podman crun cargo-deny cargo-audit` |
