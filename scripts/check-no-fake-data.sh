#!/usr/bin/env bash
# CI honesty & release-purity gate (RT-32 / Brief §0.1).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

echo "[1/3] Checking non-test Rust sources for fake-progress / placeholder smells..."
mapfile -t FILES < <(find crates -name '*.rs' \
  -not -path '*/tests/*' -not -path '*/benches/*' -not -path '*/examples/*' \
  -not -name '*_test.rs' -not -name 'tests.rs' | sort)

if [ "${#FILES[@]}" -eq 0 ]; then
  echo "error: no source files found under crates/" >&2
  exit 1
fi

fail=0
check_hard() {
  local label="$1" re="$2" out
  out=$(grep -niE "$re" "${FILES[@]}" 2>/dev/null || true)
  if [ -n "$out" ]; then
    echo "FAIL [$label]:" >&2
    echo "$out" >&2
    fail=1
  fi
}

check_hard "todo!() / unimplemented!() in non-test code" 'todo!\(|unimplemented!\('
check_hard "randomness in non-test code" '\brand::|thread_rng|fastrand|\brandom\('
check_hard "rkyv access_unchecked (RT-25 banned)" '^\s*[^/].*access_unchecked'

# Strip trailing // comments and stop at #[cfg(test)] module boundaries so test assertions
# can verify RIG_SUDO_PASS scrubbing while production code can never set or read it.
sudo_leak=$(python3 - "${FILES[@]}" <<'PY'
import sys
allowed = (
    'env_remove("RIG_SUDO_PASS")',
    '== "RIG_SUDO_PASS"',
    '!= "RIG_SUDO_PASS"',
    'matches!(k.as_str(), "RIG_SUDO_PASS"',
)
bad = []
for path in sys.argv[1:]:
    with open(path, encoding="utf-8") as f:
        for lineno, line in enumerate(f, 1):
            stripped = line.strip()
            if stripped == "#[cfg(test)]":
                break
            code = line.split("//", 1)[0]
            if "RIG_SUDO_PASS" in code and not any(tok in code for tok in allowed):
                bad.append(f"{path}:{lineno}:{line.rstrip()}")
if bad:
    print("\n".join(bad))
PY
)
if [ -n "$sudo_leak" ]; then
  echo "FAIL [RIG_SUDO_PASS credential env var (F-01 banned)]:" >&2
  echo "$sudo_leak" >&2
  fail=1
fi

if [ "$fail" -ne 0 ]; then
  exit 1
fi

echo "[2/3] Checking Cargo manifests for default demo feature..."
python3 - <<'PY'
import glob, sys, tomllib
bad = []
for path in sorted(glob.glob("crates/*/Cargo.toml")):
    with open(path, "rb") as f:
        data = tomllib.load(f)
    default = data.get("features", {}).get("default", [])
    if "demo" in default:
        bad.append(path)
if bad:
    print(f"FAIL: 'demo' must never be in default Cargo features: {bad}", file=sys.stderr)
    sys.exit(1)
PY

echo "[3/3] Running tracked heuristic scan-no-fake-data.sh..."
if [ ! -x "$ROOT/scripts/scan-no-fake-data.sh" ]; then
  echo "FAIL: scripts/scan-no-fake-data.sh missing or not executable" >&2
  exit 1
fi
"$ROOT/scripts/scan-no-fake-data.sh" "$ROOT"

if [ "${1:-}" != "" ]; then
  if [ ! -f "$1" ]; then
    echo "FAIL: release binary '$1' not found" >&2
    exit 1
  fi
  echo "[bin] Inspecting release binary '$1' for DEMO DATA markers..."
  if ! command -v strings >/dev/null 2>&1; then
    echo "FAIL: 'strings' binary not found; cannot verify release purity" >&2
    exit 1
  fi
  if strings "$1" | grep -F "DEMO DATA" >/dev/null 2>&1; then
    echo "FAIL: release binary contains 'DEMO DATA' marker" >&2
    exit 1
  fi
fi

echo "no-fake-data checks passed."
