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

# Ban setting or exporting RIG_SUDO_PASS (allow explicit env_remove/scrubbing guards).
sudo_leak=$(grep -n 'RIG_SUDO_PASS' "${FILES[@]}" 2>/dev/null \
  | grep -vE ':[0-9]+:\s*//' \
  | grep -v 'env_remove("RIG_SUDO_PASS")' \
  | grep -v '== "RIG_SUDO_PASS"' || true)
if [ -n "$sudo_leak" ]; then
  echo "FAIL [RIG_SUDO_PASS credential env var (F-01 banned)]:" >&2
  echo "$sudo_leak" >&2
  fail=1
fi

if [ "$fail" -ne 0 ]; then
  exit 1
fi

echo "[2/3] Checking Cargo manifests for default demo feature..."
if grep -rnE '^\s*default\s*=.*"demo"' crates/*/Cargo.toml >/dev/null 2>&1; then
  echo "FAIL: 'demo' must never be in default Cargo features" >&2
  exit 1
fi

if [ -x ".agents/skills/no-fake-data/scripts/scan.sh" ]; then
  echo "[3/3] Running heuristic scan.sh..."
  .agents/skills/no-fake-data/scripts/scan.sh "$ROOT"
fi

if [ "${1:-}" != "" ] && [ -f "$1" ]; then
  echo "[bin] Inspecting release binary '$1' for DEMO DATA markers..."
  if command -v strings >/dev/null 2>&1; then
    if strings "$1" | grep -F "DEMO DATA" >/dev/null 2>&1; then
      echo "FAIL: release binary contains 'DEMO DATA' marker" >&2
      exit 1
    fi
  fi
fi

echo "no-fake-data checks passed."
