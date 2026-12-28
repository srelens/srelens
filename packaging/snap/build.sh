#!/bin/sh
# Packs a release AppImage as a snap.
#
#   sh packaging/snap/build.sh 1.2.3 srelens_1.2.3_amd64.AppImage OUT_DIR
#
# Writes OUT_DIR/srelens_1.2.3_amd64.snap. Needs snap (snapd) and patchelf.
set -eu

usage="usage: build.sh VERSION APPIMAGE OUT_DIR"
version="${1:?$usage}"
appimage="${2:?$usage}"
out="${3:?$usage}"
here="$(cd "$(dirname "$0")" && pwd)"

fail() {
    echo "::error::$*" >&2
    exit 1
}

printf '%s\n' "$version" | grep -qxE '[0-9]+\.[0-9]+\.[0-9]+' ||
    fail "'$version' is not a stable X.Y.Z version"
[ -f "$appimage" ] || fail "no AppImage at $appimage"
appimage="$(realpath "$appimage")"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cp "$appimage" "$work/app"
chmod 755 "$work/app"
(cd "$work" && ./app --appimage-extract > /dev/null)
root="$work/squashfs-root"

mkdir -p "$root/meta/gui"
sed "s/^version: .*/version: $version/" "$here/snap.yaml" > "$root/meta/snap.yaml"
cp "$here/launch.sh" "$root/launch"
cp "$root/usr/share/icons/hicolor/128x128/apps/srelens.png" "$root/meta/gui/srelens.png"
# snapd replaces ${SNAP} in Icon= itself.
# shellcheck disable=SC2016
sed 's|^Icon=.*|Icon=${SNAP}/meta/gui/srelens.png|' \
    "$root/usr/share/applications/srelens.desktop" > "$root/meta/gui/srelens.desktop"

# The bundled libraries are all in usr/lib. WebKitGTK's helper processes and
# GTK's modules sit deeper and look only beside themselves, because AppRun
# would have set LD_LIBRARY_PATH (see launch.sh). Point each of them there.
lib="$root/usr/lib"
find "$lib" -mindepth 2 -type f > "$work/nested"
while IFS= read -r file; do
    [ "$(head -c 4 "$file" | tr -d '\177')" = ELF ] || continue
    patchelf --set-rpath "\$ORIGIN/$(realpath --relative-to="$(dirname "$file")" "$lib")" "$file"
done < "$work/nested"

# An AppImage unpacks readable by its owner alone, which snapd refuses.
chmod -R a+rX,u+w "$root"
chmod 755 "$root/launch"

mkdir -p "$out"
snap pack "$root" "$out"
