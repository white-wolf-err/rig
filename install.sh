#!/bin/sh
# Install rig by invoking ./build.sh first (unless --skip-build is passed).
# Pure POSIX sh; defaults to user-local ~/.local/bin with no sudo required.
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
BUILD_SCRIPT="$SCRIPT_DIR/build.sh"

usage() {
    cat <<'EOF'
Usage: ./install.sh [OPTIONS]

Builds rig via ./build.sh and installs it to PREFIX/bin/rig (default: ~/.local/bin/rig).

Install options:
  --prefix <dir>      Install prefix (env: PREFIX, default: ~/.local)
  --bin-dir <dir>     Install binary directly into <dir> (overrides PREFIX/bin)
  --skip-build        Install the already-built binary without running a build
  --completions       Also install zsh, bash, and fish completions
  --no-modify-path    Do not add the install directory to your shell config
  --dry-run           Show what would be done without building or copying files
  -h, --help          Show this help message

Build options (forwarded to ./build.sh):
  --host              Build for the native host target (dynamic linking)
  --target <triple>   Build for an explicit Rust target triple
  --debug             Build the debug profile instead of release
  --no-verify         Skip the static-linking check for musl builds

Environment variables:
  PREFIX              Same as --prefix
  DESTDIR             Staging root prepended to install paths (for packaging)
EOF
}

log() {
    printf '%s\n' "$*" >&2
}

die() {
    printf 'install.sh: error: %s\n' "$*" >&2
    exit 1
}

[ -x "$BUILD_SCRIPT" ] || [ -f "$BUILD_SCRIPT" ] || die "build.sh not found at '$BUILD_SCRIPT'"

prefix="${PREFIX:-${HOME:?HOME is not set}/.local}"
bin_dir=""
skip_build=0
install_completions=0
modify_path=1
dry_run=0

# Forwarded build options stored as newline-free flags reconstructed safely.
build_host=0
build_target=""
build_debug=0
build_no_verify=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --prefix)
            [ "$#" -ge 2 ] || die "--prefix requires a value"
            prefix="$2"
            shift
            ;;
        --prefix=*)
            prefix="${1#--prefix=}"
            [ -n "$prefix" ] || die "--prefix requires a non-empty value"
            ;;
        --bin-dir)
            [ "$#" -ge 2 ] || die "--bin-dir requires a value"
            bin_dir="$2"
            shift
            ;;
        --bin-dir=*)
            bin_dir="${1#--bin-dir=}"
            [ -n "$bin_dir" ] || die "--bin-dir requires a non-empty value"
            ;;
        --skip-build)
            skip_build=1
            ;;
        --completions)
            install_completions=1
            ;;
        --no-modify-path)
            modify_path=0
            ;;
        --dry-run)
            dry_run=1
            ;;
        --host)
            build_host=1
            build_target=""
            ;;
        --target)
            [ "$#" -ge 2 ] || die "--target requires a value"
            build_target="$2"
            build_host=0
            shift
            ;;
        --target=*)
            build_target="${1#--target=}"
            [ -n "$build_target" ] || die "--target requires a non-empty value"
            build_host=0
            ;;
        --debug)
            build_debug=1
            ;;
        --release)
            build_debug=0
            ;;
        --no-verify)
            build_no_verify=1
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

dest_root="${DESTDIR-}"
if [ -n "$bin_dir" ]; then
    dest_bin_dir="${dest_root}${bin_dir}"
else
    dest_bin_dir="${dest_root}${prefix}/bin"
fi
dest_bin="$dest_bin_dir/rig"

# Reconstruct forwarded arguments for build.sh without relying on bash arrays.
set --
if [ "$build_host" -eq 1 ]; then
    set -- "$@" --host
fi
if [ -n "$build_target" ]; then
    set -- "$@" --target "$build_target"
fi
if [ "$build_debug" -eq 1 ]; then
    set -- "$@" --debug
fi
if [ "$build_no_verify" -eq 1 ]; then
    set -- "$@" --no-verify
fi

# Choose the shell startup file and PATH line format for the current user's shell.
path_config_target() {
    target_dir="$1"
    # Normalize trailing slash (except root "/") so matching stays consistent.
    while [ "$target_dir" != "/" ] && [ "${target_dir%/}" != "$target_dir" ]; do
        target_dir="${target_dir%/}"
    done

    case "${target_dir}" in
        "$HOME")
            portable_dir='$HOME'
            ;;
        "$HOME"/*)
            portable_dir="\$HOME/${target_dir#"$HOME"/}"
            ;;
        *)
            portable_dir="$target_dir"
            ;;
    esac

    # Escape characters that are special inside double quotes (leave our leading \$HOME intact).
    escaped_rest="$(printf '%s' "${portable_dir#\$HOME}" | sed 's/\\/\\\\/g; s/"/\\"/g; s/\$/\\$/g; s/`/\\`/g')"
    case "$portable_dir" in
        \$HOME*)
            dq_dir="\$HOME${escaped_rest}"
            ;;
        *)
            dq_dir="$escaped_rest"
            ;;
    esac

    shell_name="$(basename -- "${SHELL:-sh}")"
    case "$shell_name" in
        zsh)
            rc_file="${ZDOTDIR:-$HOME}/.zshrc"
            rc_line="export PATH=\"${dq_dir}:\$PATH\""
            rc_source="source \"$rc_file\""
            ;;
        fish)
            rc_file="${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish"
            rc_line="fish_add_path -g \"${dq_dir}\""
            rc_source="source \"$rc_file\""
            ;;
        bash)
            rc_file="$HOME/.bashrc"
            rc_line="export PATH=\"${dq_dir}:\$PATH\""
            rc_source="source \"$rc_file\""
            ;;
        *)
            rc_file="$HOME/.profile"
            rc_line="export PATH=\"${dq_dir}:\$PATH\""
            rc_source=". \"$rc_file\""
            ;;
    esac
}

ere_escape() {
    printf '%s' "$1" | sed 's/[][\.^$*+?(){}|]/\\&/g'
}

rc_has_dir() {
    rc_path="$1"
    raw_dir="$2"
    [ -f "$rc_path" ] || return 1
    case "$raw_dir" in
        "$HOME"/*)
            home_rel="\$HOME/${raw_dir#"$HOME"/}"
            tilde_rel="~/${raw_dir#"$HOME"/}"
            ;;
        "$HOME")
            home_rel='$HOME'
            tilde_rel='~'
            ;;
        *)
            home_rel="$raw_dir"
            tilde_rel="$raw_dir"
            ;;
    esac
    e_raw="$(ere_escape "$raw_dir")"
    e_home="$(ere_escape "$home_rel")"
    e_tilde="$(ere_escape "$tilde_rel")"
    # Match exact uncommented PATH / fish_add_path lines referencing this directory.
    grep -Eq "^[[:space:]]*(export[[:space:]]+)?PATH=.*(${e_raw}|${e_home}|${e_tilde})([:/\"'[:space:]]|\$)" "$rc_path" \
        || grep -Eq "^[[:space:]]*fish_add_path[[:space:]].*(${e_raw}|${e_home}|${e_tilde})([/\"'[:space:]]|\$)" "$rc_path"
}

maybe_add_to_path() {
    [ -z "$dest_root" ] || return 0
    norm_bin_dir="$dest_bin_dir"
    while [ "$norm_bin_dir" != "/" ] && [ "${norm_bin_dir%/}" != "$norm_bin_dir" ]; do
        norm_bin_dir="${norm_bin_dir%/}"
    done
    case ":${PATH-}:" in
        *":$norm_bin_dir:"*)
            return 0
            ;;
    esac

    path_config_target "$norm_bin_dir"

    if [ "$modify_path" -eq 0 ]; then
        log "Note: '$norm_bin_dir' is not in your PATH."
        log "Add it with: $rc_line"
        return 0
    fi

    if [ "$dry_run" -eq 1 ]; then
        if rc_has_dir "$rc_file" "$norm_bin_dir"; then
            log "Would leave $rc_file unchanged ('$norm_bin_dir' already configured)"
        else
            log "Would add '$norm_bin_dir' to PATH in $rc_file"
        fi
        return 0
    fi

    if rc_has_dir "$rc_file" "$norm_bin_dir"; then
        log "Note: '$norm_bin_dir' is already configured in $rc_file."
        log "Restart your shell or run: $rc_source"
        return 0
    fi

    rc_dir="$(dirname -- "$rc_file")"
    if mkdir -p "$rc_dir" 2>/dev/null && printf '\n# Added by rig install.sh\n%s\n' "$rc_line" >> "$rc_file" 2>/dev/null; then
        log "Added '$norm_bin_dir' to PATH in $rc_file"
        log "Restart your shell or run: $rc_source"
    else
        log "Note: '$norm_bin_dir' is not in your PATH and could not update $rc_file."
        log "Add it manually with: $rc_line"
    fi
}

if [ "$dry_run" -eq 1 ]; then
    expected_bin="$(sh "$BUILD_SCRIPT" --path-only "$@")"
    if [ "$skip_build" -eq 1 ]; then
        log "Would skip build and use: $expected_bin"
    else
        log "Would run: $BUILD_SCRIPT $*"
        log "Would produce: $expected_bin"
    fi
    log "Would install: $expected_bin -> $dest_bin (mode 0755)"
    if [ "$install_completions" -eq 1 ]; then
        log "Would install zsh/bash/fish completions under ${dest_root}${prefix}/share/"
    fi
    maybe_add_to_path
    exit 0
fi

if [ "$skip_build" -eq 1 ]; then
    bin_path="$(sh "$BUILD_SCRIPT" --path-only "$@")"
    [ -x "$bin_path" ] || die "binary not found at '$bin_path' (run ./build.sh first or omit --skip-build)"
    log "Skipping build; using existing binary: $bin_path"
else
    bin_path="$(sh "$BUILD_SCRIPT" --print-path "$@")"
fi

command -v install >/dev/null 2>&1 || die "'install' utility not found in PATH"

install -d "$dest_bin_dir"
install -m 0755 "$bin_path" "$dest_bin"
log "Installed: $dest_bin"

if [ "$install_completions" -eq 1 ]; then
    if "$dest_bin" --version >/dev/null 2>&1; then
        share_dir="${dest_root}${prefix}/share"
        install -d \
            "$share_dir/zsh/site-functions" \
            "$share_dir/bash-completion/completions" \
            "$share_dir/fish/vendor_completions.d"
        "$dest_bin" completions zsh > "$share_dir/zsh/site-functions/_rig"
        "$dest_bin" completions bash > "$share_dir/bash-completion/completions/rig"
        "$dest_bin" completions fish > "$share_dir/fish/vendor_completions.d/rig.fish"
        log "Installed shell completions under $share_dir"
    else
        log "Note: skipped shell completions because '$dest_bin' cannot run on this host."
    fi
fi

# Ensure the installed directory is available in PATH for future shells (skip staged DESTDIR installs).
maybe_add_to_path
