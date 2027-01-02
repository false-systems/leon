#!/bin/sh
# Thin wrapper: the installer's logic is in the binary (`leon install`), after
# the shell's launcher replacement could delete an executable that already sat
# at the launcher path. This only finds the executable and execs it.
set -eu

leon_bin=${LEON_BIN:-}
if [ -z "$leon_bin" ]; then
    leon_bin=$(command -v leon 2>/dev/null || true)
fi
if [ -z "$leon_bin" ]; then
    for candidate in "$HOME/.cargo/bin/leon" "$HOME/.local/bin/leon"; do
        if [ -f "$candidate" ] && [ -x "$candidate" ]; then
            leon_bin=$candidate
            break
        fi
    done
fi
if [ -z "$leon_bin" ]; then
    printf '%s\n' 'Leon executable not found; install Leon first or set LEON_BIN to its path' >&2
    exit 1
fi

if [ -n "${PREFIX:-}" ]; then
    exec "$leon_bin" install --prefix "$PREFIX"
fi
exec "$leon_bin" install
