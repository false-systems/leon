#!/bin/sh
# Vendors the false-protocol occurrence envelope definition Leon's reader
# (src/raw.rs) follows, and pins it. Leon keeps no src/occurrence/protocol.rs
# copy like the four tools; its envelope checks are inline, so the upstream
# definition they follow is vendored here instead and machine-checked.
# The only writer of vendor/false-protocol/ and vendor/false-protocol.contract.
# Usage: scripts/vendor-false-protocol.sh --check | <false-protocol-checkout> <commit>
set -eu

scripts=$(dirname "$0")
root=$(cd "$scripts/.." && pwd)
out="$root/vendor/false-protocol"
pin="$root/vendor/false-protocol.contract"
files="src/occurrence/event.rs src/occurrence/types.rs src/occurrence/time.rs src/occurrence/store.rs"

digest() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d' ' -f1
  else
    sha256sum "$1" | cut -d' ' -f1
  fi
}

fail() {
  echo "vendor-false-protocol: $1" >&2
  exit 1
}

# Rebuild the pin the vendored bytes and the recorded commit imply, and
# compare. Refuse unexpected entries before verifying anything.
check() {
  [ -d "$out" ] || fail "missing $out"
  [ -f "$pin" ] || fail "missing $pin"
  found=$(cd "$out" && find . -type f | sed 's|^\./||' | LC_ALL=C sort)
  expected=$(printf '%s\n' $files | LC_ALL=C sort)
  [ "$found" = "$expected" ] || fail "unexpected entries in $out"
  commit=$(sed -n 's/^commit: //p' "$pin")
  case "$commit" in
    *[!0-9a-f]* | "") fail "expected full Git commit id in pin" ;;
  esac
  [ ${#commit} -eq 40 ] || fail "expected full Git commit id in pin"
  expected_pin="$root/vendor/.pin-expected.$$"
  trap 'rm -f "$expected_pin"' EXIT
  {
    printf 'source: false-systems/false-protocol\ncommit: %s\n' "$commit"
    for f in $files; do
      printf 'sha256: %s %s\n' "$(digest "$out/$f")" "$f"
    done
  } >"$expected_pin"
  cmp -s "$expected_pin" "$pin" || fail "contract source, file list or digest mismatch"
  rm -f "$expected_pin"
  trap - EXIT
  echo "false-protocol vendor pin verified"
}

refresh() {
  [ $# -eq 2 ] || {
    echo "usage: $0 --check | <false-protocol-checkout> <commit>" >&2
    exit 2
  }
  commit=$(git -C "$1" rev-parse --verify "$2^{commit}")
  stage="$root/vendor/.false-protocol-staging"
  backup="$root/vendor/.false-protocol-previous"
  [ ! -e "$stage" ] || fail "remove the leftover $stage first"
  [ ! -e "$backup" ] || fail "remove the leftover $backup first"
  mkdir -p "$stage"
  for f in $files; do
    mkdir -p "$stage/$(dirname "$f")"
    git -C "$1" show "$commit:$f" >"$stage/$f"
  done
  {
    printf 'source: false-systems/false-protocol\ncommit: %s\n' "$commit"
    for f in $files; do
      printf 'sha256: %s %s\n' "$(digest "$stage/$f")" "$f"
    done
  } >"$stage.pin"
  mkdir -p "$root/vendor"
  # Swap the directory, then the pin; restore the previous copy on failure.
  if [ -d "$out" ]; then
    mv "$out" "$backup"
  fi
  if mv "$stage" "$out" && mv "$stage.pin" "$pin"; then
    rm -rf "$backup"
  else
    rm -rf "$out"
    [ ! -d "$backup" ] || mv "$backup" "$out"
    fail "publish failed; previous copy restored"
  fi
  check
}

case "${1:-}" in
  --check)
    [ $# -eq 1 ] || {
      echo "usage: $0 --check | <false-protocol-checkout> <commit>" >&2
      exit 2
    }
    check
    ;;
  "")
    echo "usage: $0 --check | <false-protocol-checkout> <commit>" >&2
    exit 2
    ;;
  *)
    refresh "$@"
    ;;
esac
