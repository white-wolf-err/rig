# Add a Custom Repository

Add a Flatpak remote (such as Flathub), Fedora COPR repository, Ubuntu/Debian PPA, or `.repo` URL through `rig` with live command preview and zero shell piping.

**What it assumes:** [Custom repository specifications](../learn/02-domain-and-identity.md#custom-repository-specifications) and [PTY engine](../learn/03-execution-engine.md#pty-engine).

## 1. Open the modal

Launch `rig` and press `a` from the main screen. (You can override this binding under `[keys]` with `add_repo` — see [Keybindings](../reference/keybindings.md).)

## 2. Paste or type a supported spec

[`parse_custom_repo_spec`](../reference/rig-core.md#parse_custom_repo_spec) accepts these structured formats depending on [`HostRepoCaps`](../reference/rig-core.md#hostrepocaps):

| Source | Input example | Command built by [`plan_add_repo`](../reference/rig-core.md#plan_add_repo) | Root needed |
| --- | --- | --- | --- |
| Flatpak (any distro with `flatpak`) | `flathub` | `flatpak remote-add --if-not-exists --user flathub https://dl.flathub.org/repo/flathub.flatpakrepo` | No (`--user`) |
| Flatpak custom remote | `gnome https://nightly.gnome.org/gnome-nightly.flatpakrepo` | `flatpak remote-add --if-not-exists --user gnome https://...` | No (`--user`) |
| Fedora / DNF COPR | `copr:owner/project` or `https://copr.fedorainfracloud.org/coprs/owner/project/` | `dnf5 copr enable -y owner/project` (or `dnf`) | Yes |
| Fedora / DNF `.repo` file | `https://example.com/tool.repo` | `dnf5 config-manager addrepo --from-repofile=https://...` (`dnf4`: `--add-repo`) | Yes |
| Ubuntu / Debian PPA | `ppa:owner/name` | `add-apt-repository -y ppa:owner/name` | Yes |
| openSUSE / Zypper | `myrepo https://example.com/repo/` or `https://example.com/tool.repo` | `zypper addrepo --refresh ...` | Yes |

On Arch (`pacman`) and Alpine (`apk`), Flatpak remotes work directly; native repos are configured manually in `/etc/pacman.conf` and `/etc/apk/repositories`.

## 3. Check safety validation and preview

- Only `https://` URLs are accepted; `http://`, whitespace, control characters, leading `-` arguments, and shell metacharacters are rejected.
- Bracketed paste strips newlines so pasting a URL never auto-submits.
- On Debian/Ubuntu, if `add-apt-repository` is missing, `rig` reports that `software-properties-common` must be installed first rather than auto-installing it.
- Verify the live command preview line inside the modal before pressing `Enter`.

## 4. Run and refresh

Press `Enter` to run the previewed command inside the live PTY modal. On Flatpak success, `rig` triggers a fresh Flatpak catalog load automatically. All runs are recorded in `history.jsonl`.
