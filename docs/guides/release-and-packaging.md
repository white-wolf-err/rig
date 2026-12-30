# Build and Publish a Release

Build a verified static `musl` binary, generate `SHA256SUMS`, and publish a GitHub Release compatible with automated installers (such as `~/Forge/deploy.py`).

**What it assumes:** [Why rig exists](../learn/01-why-rig-exists.md) and [Contributor quick start](../quick-starts/contributor.md).

## Release asset contract

Automated installers fetch from `https://github.com/white-wolf-err/rig/releases/latest/download/`:

| Asset name | Architecture / purpose |
| --- | --- |
| `rig` | Static `x86_64-unknown-linux-musl` binary |
| `rig-arm64` | Static `aarch64-unknown-linux-musl` binary (optional when built on/with an ARM64 cross-toolchain) |
| `SHA256SUMS` | Standard `sha256sum` lines (`<64-hex>  rig`) verified before replacing `~/.local/bin/rig` |

## 1. Run pre-release gates

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test --doc --workspace
python3 scripts/check-docs.py
cargo deny check
cargo audit
```

## 2. Update version and changelog

1. Confirm `version` in `Cargo.toml` matches the target release tag (`vX.Y.Z`).
2. Promote the `Unreleased` section in [`CHANGELOG.md`](../../CHANGELOG.md) to `## X.Y.Z — YYYY-MM-DD`.
3. Commit, tag, and push:

```bash
git add -A
git commit -m "chore(release): prepare vX.Y.Z"
git tag -a vX.Y.Z -m "rig vX.Y.Z"
git push origin main
git push origin vX.Y.Z
```

## 3. Build the static binary and checksum

```bash
./build.sh
./target/x86_64-unknown-linux-musl/release/rig --version
tmp="$(mktemp -d)"
cp target/x86_64-unknown-linux-musl/release/rig "$tmp/rig"
(cd "$tmp" && sha256sum rig > SHA256SUMS && cat SHA256SUMS)
```

If an `aarch64-unknown-linux-musl` linker is available (or downloaded from the `build-arm64` CI artifact `rig-arm64`), copy it to `"$tmp/rig-arm64"` and generate `SHA256SUMS` covering both binaries:

```bash
(cd "$tmp" && sha256sum rig rig-arm64 > SHA256SUMS && cat SHA256SUMS)
```

Otherwise note honestly in the release body that `rig-arm64` is not attached.

## Deferred packaging options (post-1.0)

- **Native `.deb` / `.rpm` packages** and **opt-in manual `rig self-update`** are intentionally deferred past `v1.0.0` to keep the release contract minimal and dependency-free.
- **AUR packaging** is deferred while new AUR account registrations remain closed; revisit with a non-colliding package name (such as `rig-tui`) once registrations reopen.

## 4. Publish and verify

```bash
gh release create vX.Y.Z "$tmp/rig" "$tmp/SHA256SUMS" \
  --repo white-wolf-err/rig \
  --title "rig vX.Y.Z" \
  --latest \
  --notes-file "$tmp/notes.md"
rm -rf "$tmp"

curl -fsSL https://github.com/white-wolf-err/rig/releases/latest/download/SHA256SUMS
curl -fsSLI -o /dev/null -w "rig HTTP %{http_code}\n" https://github.com/white-wolf-err/rig/releases/latest/download/rig
```

Confirm the printed SHA-256 matches GitHub's asset digest and `HTTP 200` is returned.
