#!/bin/sh
# Build rig (never installs). Pure POSIX sh so it works across all Linux distros
# including minimal/BusyBox environments without bash, make, or just.
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
MANIFEST="$SCRIPT_DIR/Cargo.toml"

usage() {
    cat <<'EOF'
Usage: ./build.sh [OPTIONS]

Builds the rig binary without installing it.

Defaults to a static musl release build for the current architecture
(x86_64-unknown-linux-musl or aarch64-unknown-linux-musl).

Options:
  --host              Build for the native host target (dynamic linking)
  --target <triple>   Build for an explicit Rust target triple
  --debug             Build the debug profile instead of release
  --no-verify         Skip the static-linking check for musl builds
  --print-path        Print the built binary path to stdout (logs go to stderr)
  --path-only         Print the expected binary path and exit without building
  -h, --help          Show this help message
EOF
}

log() {
    printf '%s\n' "$*" >&2
}

die() {
    printf 'build.sh: error: %s\n' "$*" >&2
    exit 1
}

detect_musl_target() {
    arch="$(uname -m)"
    case "$arch" in
        x86_64|amd64)
            printf '%s\n' "x86_64-unknown-linux-musl"
            ;;
        aarch64|arm64)
            printf '%s\n' "aarch64-unknown-linux-musl"
            ;;
        *)
            die "unsupported architecture '$arch' for default musl build; pass --host or --target <triple>"
            ;;
    esac
}

profile="release"
use_host=0
target=""
verify=1
print_path=0
path_only=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --host)
            use_host=1
            target=""
            ;;
        --target)
            [ "$#" -ge 2 ] || die "--target requires a value"
            target="$2"
            use_host=0
            shift
            ;;
        --target=*)
            target="${1#--target=}"
            [ -n "$target" ] || die "--target requires a non-empty value"
            use_host=0
            ;;
        --debug)
            profile="debug"
            ;;
        --release)
            profile="release"
            ;;
        --no-verify)
            verify=0
            ;;
        --print-path)
            print_path=1
            ;;
        --path-only)
            path_only=1
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            die "unknown option '$1' (see --help)"
            ;;
    esac
    shift
done

if [ "$use_host" -eq 0 ] && [ -z "$target" ]; then
    target="$(detect_musl_target)"
fi

target_dir="${CARGO_TARGET_DIR:-$SCRIPT_DIR/target}"
if [ -n "$target" ]; then
    bin_path="$target_dir/$target/$profile/rig"
else
    bin_path="$target_dir/$profile/rig"
fi

if [ "$path_only" -eq 1 ]; then
    printf '%s\n' "$bin_path"
    exit 0
fi

command -v cargo >/dev/null 2>&1 || die "cargo not found in PATH; install Rust >= 1.88 (https://rustup.rs)"

linker_hint() {
    if [ -r /etc/os-release ]; then
        os_id="$(. /etc/os-release && printf '%s %s' "${ID:-}" "${ID_LIKE:-}")"
        case "$os_id" in
            *debian*|*ubuntu*)
                printf '%s\n' "sudo apt update && sudo apt install -y build-essential"
                return 0
                ;;
            *arch*)
                printf '%s\n' "sudo pacman -S --needed base-devel"
                return 0
                ;;
            *fedora*|*rhel*|*centos*|*rocky*)
                printf '%s\n' "sudo dnf install -y gcc"
                return 0
                ;;
            *alpine*)
                printf '%s\n' "sudo apk add build-base"
                return 0
                ;;
            *suse*)
                printf '%s\n' "sudo zypper install -y gcc"
                return 0
                ;;
        esac
    fi
    printf '%s\n' "install a C compiler/linker (e.g. build-essential, base-devel, or gcc)"
}

check_linker() {
    # Skip if the user configured an explicit linker or CC override.
    if [ -n "${CC:-}" ]; then
        return 0
    fi
    if [ -n "$target" ]; then
        env_target="$(printf '%s' "$target" | tr 'a-z-' 'A-Z_')"
        if env | grep -q "^CARGO_TARGET_${env_target}_LINKER="; then
            return 0
        fi
    fi
    if ! command -v cc >/dev/null 2>&1; then
        die "C linker 'cc' not found in PATH; run: $(linker_hint)"
    fi
}

check_linker

if [ -n "$target" ]; then
    if command -v rustup >/dev/null 2>&1; then
        if ! rustup target list --installed 2>/dev/null | grep -Fxq "$target"; then
            log "Installing Rust target '$target' via rustup..."
            rustup target add "$target" >&2
        fi
    else
        log "Note: rustup not found; assuming target '$target' is already installed."
    fi
fi

# Build command using positional args (POSIX-safe; avoids arrays).
set -- build --manifest-path "$MANIFEST"
if [ "$profile" = "release" ]; then
    set -- "$@" --release
fi
if [ -n "$target" ]; then
    set -- "$@" --target "$target"
fi

if [ -n "$target" ]; then
    log "Building rig ($profile, $target)..."
else
    log "Building rig ($profile, host target)..."
fi

# Strip builder home/workspace paths from panic locations and embedded symbol paths in release builds.
if [ "$profile" = "release" ]; then
    cargo_home="${CARGO_HOME:-${HOME:-}/.cargo}"
    remap_flags=""
    if [ -n "${HOME:-}" ] && [ -d "$cargo_home/registry/src" ]; then
        case "$cargo_home" in
            *' '*) ;;
            *) remap_flags="$remap_flags --remap-path-prefix=$cargo_home/registry/src=/cargo-registry" ;;
        esac
    fi
    case "$SCRIPT_DIR" in
        *' '*) ;;
        *) remap_flags="$remap_flags --remap-path-prefix=$SCRIPT_DIR=/rig-src" ;;
    esac
    if [ -n "${RUSTUP_HOME:-}" ]; then
        case "$RUSTUP_HOME" in
            *' '*) ;;
            *) remap_flags="$remap_flags --remap-path-prefix=$RUSTUP_HOME=/rustup" ;;
        esac
    elif [ -n "${HOME:-}" ] && [ -d "$HOME/.rustup" ]; then
        case "$HOME" in
            *' '*) ;;
            *) remap_flags="$remap_flags --remap-path-prefix=$HOME/.rustup=/rustup" ;;
        esac
    fi
    if [ -n "$remap_flags" ]; then
        RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }$remap_flags"
        export RUSTFLAGS
    fi
fi

# Redirect cargo stdout to stderr so --print-path keeps stdout machine-clean.
cargo "$@" >&2

[ -x "$bin_path" ] || die "expected binary not found at '$bin_path'"

if [ "$verify" -eq 1 ]; then
    case "$target" in
        *-musl)
            if command -v ldd >/dev/null 2>&1; then
                ldd_out="$(ldd "$bin_path" 2>&1 || true)"
                if ! printf '%s\n' "$ldd_out" | grep -qE 'not a dynamic executable|statically linked'; then
                    die "expected static musl binary, but ldd reported: $ldd_out"
                fi
                log "Verified static linking ($target)."
            fi
            ;;
    esac
fi

if [ "$print_path" -eq 1 ]; then
    printf '%s\n' "$bin_path"
else
    log "Built: $bin_path"
fi
