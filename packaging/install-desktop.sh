#!/bin/sh
# Install only Leon's desktop entry and icons, not the binary.
set -eu

prefix=${PREFIX:-"$HOME/.local"}
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)

install -d "$prefix/share/applications"
prefix=$(CDPATH= cd -- "$prefix" && pwd -P)

for size in 16 32 48 64 128 256 512; do
    dir="$prefix/share/icons/hicolor/${size}x${size}/apps"
    install -d "$dir"
    install -m 644 "$root/packaging/icons/leon-$size.png" "$dir/leon.png"
done

# GNOME's native title bars need a concrete path, not only a theme icon name.
desktop="$prefix/share/applications/leon.desktop"
icon="$prefix/share/icons/hicolor/256x256/apps/leon.png"
while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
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
