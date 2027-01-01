#!/bin/sh
# Run from the workspace root after building the release binaries.
set -eu

prefix=${DESTDIR:-}${PREFIX:-/usr/local}
release=${CARGO_TARGET_DIR:-target}/release
app_id=io.github.fullread.Paladin

install -D -m 755 -t "$prefix/bin" "$release/paladin" "$release/paladinfs"
install -D -m 644 "paladin-gui/linux/$app_id.desktop" "$prefix/share/applications/$app_id.desktop"
install -D -m 644 paladin-gui/assets/paladin-icon.png "$prefix/share/icons/hicolor/256x256/apps/$app_id.png"
