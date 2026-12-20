#!/usr/bin/env bash
# Tracked heuristic scan for fake-progress / mock-data smells in non-test Rust code.
# Usage: scan-no-fake-data.sh [repo-root]   (default: current directory)
# Hits need human review. A clean result does NOT prove compliance.
set -u
ROOT="${1:-.}"
cd "$ROOT" || exit 2

mapfile -t FILES < <(find crates -name '*.rs' \
  -not -path '*/target/*' -not -path '*/tests/*' -not -path '*/benches/*' \
  -not -path '*/examples/*' -not -name '*_test.rs' -not -name 'tests.rs' | sort)

[ "${#FILES[@]}" -eq 0 ] && { echo "no non-test .rs files found under $ROOT/crates"; exit 1; }

hits=0
check() {
  local label="$1" re="$2" out
  out=$(grep -niE "$re" "${FILES[@]}" 2>/dev/null || true)
  if [ -n "$out" ]; then
    echo "== $label"
    echo "$out" | head -40
    echo
    hits=$((hits + 1))
  fi
}

check "randomness in non-test code (is anything user-visible random?)" '\brand::|thread_rng|fastrand|\brandom\('
check "sleep/timer near progress/percent/eta words" '(progress|percent|ratio|eta|fraction|gauge|bar).*(sleep|interval|tick)|(sleep|interval|tick).*(progress|percent|ratio|eta|fraction|gauge|bar)'
check "progress incremented by constants" '(progress|percent|ratio|fraction)\s*(\+=|=\s*[a-z_.]*\s*\+)\s*[0-9.]+'
check "hardcoded sample/mock/dummy/fake/placeholder names" '\b(mock|dummy|fake|sample|placeholder|lorem)[_a-z]*\b'
check "todo!/unimplemented! on non-test paths" 'todo!\(|unimplemented!\('
check "hardcoded package-looking lists" '"(firefox|neovim|vim|git|htop|curl|wget)"\s*,'

if grep -rnE 'feature\s*=\s*"demo"' "${FILES[@]}" >/dev/null 2>&1; then
  echo "== note: a 'demo' feature exists. Confirm it is non-default in Cargo.toml and shows a visible DEMO DATA banner."
fi

echo "scan finished: $hits category(ies) with hits. Review each by hand."
exit 0
