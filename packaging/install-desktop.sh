#!/bin/sh
# Install Leon's desktop entry, icons, and launcher symlink, not the binary.
set -eu

prefix=${PREFIX:-"$HOME/.local"}
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
newline='
'

# Shell case patterns match embedded LF, unlike line-oriented grep.
validate_prefix() {
    case $1 in
        *[[:cntrl:]]* | *"$newline"*)
            printf '%s\n' 'Leon installation prefix contains unsupported control characters' >&2
            return 1
            ;;
        *%*)
            printf '%s\n' 'Leon installation prefix contains %, which this desktop launcher cannot parse; choose a prefix without %' >&2
            return 1
            ;;
    esac
}
validate_executable() {
    case $1 in
        *[[:cntrl:]]* | *"$newline"*)
            printf '%s\n' 'Leon executable path contains unsupported control characters' >&2
            return 1
            ;;
    esac
}
validate_prefix "$prefix" || exit 1

# Print a canonical path followed by a sentinel so command substitution cannot
# strip trailing newlines before validation. realpath -m also handles a prefix
# that does not exist yet; the fallback walks back to an existing ancestor.
canonicalize_path() (
    canonical_path=$1
    case $canonical_path in
        /*) ;;
        *) canonical_path=$PWD/$canonical_path ;;
    esac
    canonical_input=$canonical_path
    if canonical_path=$(realpath -m -- "$canonical_path" 2>/dev/null && printf .); then
        canonical_path=${canonical_path%.}
        canonical_path=${canonical_path%"$newline"}
        printf '%s.' "$canonical_path"
        exit 0
    fi
    canonical_path=$canonical_input
    canonical_suffix=
    while [ ! -d "$canonical_path" ]; do
        if [ -e "$canonical_path" ] || [ -L "$canonical_path" ]; then
            printf 'Not a directory: %s\n' "$canonical_path" >&2
            exit 1
        fi
        canonical_parent=$(dirname -- "$canonical_path") || exit 1
        canonical_base=$(basename -- "$canonical_path") || exit 1
        if [ "$canonical_parent" = "$canonical_path" ]; then
            exit 1
        fi
        if [ -n "$canonical_suffix" ]; then
            canonical_suffix=$canonical_base/$canonical_suffix
        else
            canonical_suffix=$canonical_base
        fi
        canonical_path=$canonical_parent
    done
    canonical_path=$(CDPATH= cd -- "$canonical_path" && pwd -P && printf .) || exit 1
    canonical_path=${canonical_path%.}
    canonical_path=${canonical_path%"$newline"}
    if [ -n "$canonical_suffix" ]; then
        canonical_path=${canonical_path%/}/$canonical_suffix
    fi
    printf '%s.' "$canonical_path"
)

# Resolve the complete executable, including its final symlink. The fallback
# uses readlink because canonicalize_path's ancestor walk is directory-only.
canonicalize_executable() (
    executable_path=$1
    case $executable_path in
        /*) ;;
        *) executable_path=$PWD/$executable_path ;;
    esac
    executable_input=$executable_path
    if executable_path=$(realpath -- "$executable_path" 2>/dev/null && printf .); then
        executable_path=${executable_path%.}
        executable_path=${executable_path%"$newline"}
        printf '%s.' "$executable_path"
        exit 0
    fi
    executable_path=$executable_input

    executable_links=0
    while [ -L "$executable_path" ]; do
        executable_links=$((executable_links + 1))
        if [ "$executable_links" -gt 40 ]; then
            printf '%s\n' 'Leon executable path has too many symbolic links' >&2
            exit 1
        fi
        executable_target=$(readlink "$executable_path" && printf .) || exit 1
        executable_target=${executable_target%.}
        executable_target=${executable_target%"$newline"}
        validate_executable "$executable_target" || exit 1
        case $executable_target in
            /*) executable_path=$executable_target ;;
            *) executable_path=$(dirname -- "$executable_path")/$executable_target ;;
        esac
    done
    if [ ! -f "$executable_path" ]; then
        exit 1
    fi
    executable_dir=$(dirname -- "$executable_path") || exit 1
    executable_base=$(basename -- "$executable_path") || exit 1
    if ! executable_dir=$(canonicalize_path "$executable_dir"); then
        exit 1
    fi
    executable_dir=${executable_dir%.}
    printf '%s/%s.' "${executable_dir%/}" "$executable_base"
)

# Resolve the executable even when a desktop session's PATH omits Cargo's bin
# directory. LEON_BIN is the explicit override for custom installations.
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
if [ -n "$leon_bin" ]; then
    validate_executable "$leon_bin" || exit 1
fi
if [ -z "$leon_bin" ] || [ ! -f "$leon_bin" ] || [ ! -x "$leon_bin" ]; then
    printf '%s\n' 'Leon executable not found; install Leon first or set LEON_BIN to its path' >&2
    exit 1
fi
if ! leon_bin=$(canonicalize_executable "$leon_bin"); then
    printf '%s\n' 'Could not resolve the complete Leon executable path' >&2
    exit 1
fi
leon_bin=${leon_bin%.}
validate_executable "$leon_bin" || exit 1

if ! canonical_prefix=$(canonicalize_path "$prefix"); then
    printf '%s\n' 'Could not resolve the Leon installation prefix' >&2
    exit 1
fi
prefix=${canonical_prefix%.}
validate_prefix "$prefix" || exit 1
launcher=$prefix/share/leon/leon
if [ -d "$launcher" ] && [ ! -L "$launcher" ]; then
    printf '%s\n' 'Leon launcher path is an existing directory; refusing to replace it' >&2
    exit 1
fi

has_no_target_directory() {
    case $1 in
        *"-T"* | *--no-target-directory*) return 0 ;;
        *) return 1 ;;
    esac
}
ln_help=$(ln --help 2>&1 || true)
mv_help=$(mv --help 2>&1 || true)
if ! has_no_target_directory "$ln_help" || ! has_no_target_directory "$mv_help"; then
    printf '%s\n' 'Leon installer requires ln and mv with -T (no-target-directory) support' >&2
    exit 1
fi
# The complete path can resolve to a different object than the original path.
if [ ! -f "$leon_bin" ] || [ ! -x "$leon_bin" ]; then
    printf '%s\n' 'Leon executable is not a regular executable file after path resolution' >&2
    exit 1
fi

install -d "$prefix/share/applications" "$prefix/share/leon"

# Keep the real executable's path out of desktop parsing. In particular, GLib
# rejects even a spec-correct %% in an Exec executable path. Replace the link
# by renaming a same-directory temporary link so failure leaves the old link.
temporary_launcher=$launcher.tmp.$$
if ln -s -T "$leon_bin" "$temporary_launcher"; then
    # Do not arm cleanup until this invocation owns the temporary object.
    trap 'rm -f "$temporary_launcher"' 0
    trap 'exit 1' 1 2 3 15
else
    status=$?
    printf '%s\n' 'Leon temporary launcher creation failed; the existing path was left untouched' >&2
    exit "$status"
fi
if mv -T -f "$temporary_launcher" "$launcher"; then
    trap - 0 1 2 3 15
else
    status=$?
    printf '%s\n' 'Leon launcher replacement failed; the destination was not removed' >&2
    exit "$status"
fi
# Exec has its own quoting and field-code rules inside the desktop entry's
# string escaping. Escape for Exec first, then escape those backslashes for
# the desktop string parser. TryExec takes only the desktop string layer.
leon_exec=$(printf '%s' "$launcher" | sed -e 's/%/%%/g' -e 's/[\\"$`]/\\&/g' -e 's/\\/\\\\/g')
leon_tryexec=$(printf '%s' "$launcher" | sed -e 's/\\/\\\\/g')

for size in 16 32 48 64 128 256 512; do
    dir="$prefix/share/icons/hicolor/${size}x${size}/apps"
    install -d "$dir"
    install -m 644 "$root/packaging/icons/leon-$size.png" "$dir/leon.png"
done

# GNOME's native title bars need a concrete path, not only a theme icon name.
desktop="$prefix/share/applications/leon.desktop"
icon_path=$prefix/share/icons/hicolor/256x256/apps/leon.png
icon=$(printf '%s' "$icon_path" | sed -e 's/\\/\\\\/g')
while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
        Exec=leon) printf 'Exec="%s"\n' "$leon_exec" ;;
        TryExec=leon) printf 'TryExec=%s\n' "$leon_tryexec" ;;
        Icon=leon) printf 'Icon=%s\n' "$icon" ;;
        *) printf '%s\n' "$line" ;;
    esac
done < "$root/packaging/leon.desktop" > "$desktop"
chmod 644 "$desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$prefix/share/applications"
fi
if [ -f "$prefix/share/icons/hicolor/index.theme" ] \
    && command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$prefix/share/icons/hicolor"
fi

config_home=${XDG_CONFIG_HOME:-"$HOME/.config"}
case "$config_home" in
    /*) ;;
    *) config_home="$HOME/.config" ;;
esac
if [ ! -f "$config_home/leon/checkouts.json" ]; then
    printf 'Note: no Leon checkout is configured. Create %s/leon/checkouts.json with a JSON array of checkout paths.\n' \
        "$config_home" >&2
fi
