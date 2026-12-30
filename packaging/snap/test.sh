#!/bin/sh
# Tests for build.sh and launch.sh, over a stand-in AppImage.
#
#   sh packaging/snap/test.sh
#
# Needs snap, unsquashfs, patchelf, convert (ImageMagick) and tesseract. Installing the result for real is smoke.sh's job.
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
failures=0

check() {
    name="$1"
    shift
    if "$@" > "$work/out" 2>&1; then
        echo "ok   $name"
    else
        echo "FAIL $name"
        sed 's/^/     /' "$work/out"
        failures=$((failures + 1))
    fi
}

refuses() { ! "$@"; }

# Unpacks itself as --appimage-extract does. Its srelens prints what it was
# given, and its AppRun is the one the snap must not use.
appimage="$work/srelens_1.2.3_amd64.AppImage"
cat > "$appimage" <<'EOS'
#!/bin/sh
[ "$1" = --appimage-extract ] || exit 2
umask 077
r=squashfs-root
mkdir -p $r/usr/bin $r/apprun-hooks $r/usr/share/applications $r/usr/share/icons/hicolor/128x128/apps
printf '#!/bin/sh\necho "wrong launcher"\n' > $r/AppRun
printf 'export GTK_PATH="$APPDIR/usr/lib/gtk-3.0"\n' > $r/apprun-hooks/linuxdeploy-plugin-gtk.sh
cat > $r/usr/bin/srelens <<'EOP'
#!/bin/sh
echo "args=$* cwd=$PWD gtk=$GTK_PATH appdir=$APPDIR appimage=${APPIMAGE-unset} ld=${LD_LIBRARY_PATH-unset}"
EOP
mkdir -p $r/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/injected-bundle
printf 'data\n' > $r/usr/lib/x86_64-linux-gnu/not-a-binary
for helper in WebKitWebProcess WebKitNetworkProcess injected-bundle/bundle.so; do
    cp /bin/true $r/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/$helper
done
printf 'launcher\n' > $r/usr/bin/srelens-sandbox-launch
chmod 755 $r/AppRun $r/usr/bin/*
printf '[Desktop Entry]\nExec=srelens %%u\nIcon=srelens\nName=srelens\nType=Application\nMimeType=x-scheme-handler/srelens\n' > $r/usr/share/applications/srelens.desktop
printf 'png' > $r/usr/share/icons/hicolor/128x128/apps/srelens.png
EOS
chmod 755 "$appimage"

build() { sh "$here/build.sh" "$@"; }

check "packs a release" build 1.2.3 "$appimage" "$work/out.d"
snap="$work/out.d/srelens_1.2.3_amd64.snap"
check "names the snap after its version" test -f "$snap"
root="$work/root"
check "is a readable snap" unsquashfs -q -n -d "$root" "$snap"
check "carries the version" grep -qx "version: 1.2.3" "$root/meta/snap.yaml"
check "is classic" grep -qx "confinement: classic" "$root/meta/snap.yaml"
check "keeps the sandbox launcher beside srelens" test -x "$root/usr/bin/srelens-sandbox-launch"
check "has the desktop entry" grep -qx 'Exec=srelens %u' "$root/meta/gui/srelens.desktop"
check "handles srelens:// links" grep -qx 'MimeType=x-scheme-handler/srelens' "$root/meta/gui/srelens.desktop"
# shellcheck disable=SC2016
# Without this they load the host's WebKitGTK, or none.
for helper in WebKitWebProcess WebKitNetworkProcess injected-bundle/bundle.so; do
    case "$helper" in
        */*) up='$ORIGIN/../../..' ;;
        *) up='$ORIGIN/../..' ;;
    esac
    patchelf --print-rpath "$root/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/$helper" > "$work/rpath" 2>&1 || true
    check "$helper finds the snap's libraries" grep -qxF "$up" "$work/rpath"
done
# snapd fills in ${SNAP}; it is written literally.
# shellcheck disable=SC2016
check "has an icon snapd can find" grep -qxF 'Icon=${SNAP}/meta/gui/srelens.png' "$root/meta/gui/srelens.desktop"
check "ships that icon" test -s "$root/meta/gui/srelens.png"

# What the snap runs. A variable inherited from an AppImage or a library path
# of the snap's own would otherwise reach srelens and every tool it starts.
said="$(SNAP="$root" APPDIR=/elsewhere APPIMAGE=/elsewhere/other.AppImage "$root/launch" --flag 'a b' 2>&1 || true)"
want="args=--flag a b cwd=$root/usr gtk=$root/usr/lib/gtk-3.0 appdir=$root appimage=unset ld=unset"
echo "$said" > "$work/said"
check "starts srelens with the snap's own files (said: $said)" grep -qxF "$want" "$work/said"

check "refuses a pre-release version" refuses build 1.2.3-45 "$appimage" "$work/no"
check "refuses a missing AppImage" refuses build 1.2.3 "$work/none.AppImage" "$work/no"

# What smoke.sh takes for a window that opened. A page that failed to load
# leaves a live process and an empty window, or WebKit's own error.
picture() {
    convert -size 1440x900 'xc:#0b0b12' -fill '#c8c8d0' -pointsize 15 -gravity center \
        -annotate 0 "$1" "$work/window.png"
}
shows_ui() { sh "$here/shows-ui.sh" "$work/window.png"; }
picture "srelens seals its stored secrets"
check "sees srelens in its window" shows_ui
picture ""
check "refuses an empty window" refuses shows_ui
picture "Could not connect to localhost: Connection refused"
check "refuses an error page" refuses shows_ui

[ "$failures" -eq 0 ] || { echo "$failures failed"; exit 1; }
echo "all passed"
