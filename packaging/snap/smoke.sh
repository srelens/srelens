#!/bin/sh
# Installs a snap built by build.sh and starts it, as a user would.
#
#   sh packaging/snap/smoke.sh srelens_1.2.3_amd64.snap [SCREENSHOT.png]
#
# INSTALLS the snap on this machine (sudo) and leaves it there; meant for a
# throwaway runner. Needs snapd, xvfb-run, dbus-run-session and, for the
# screenshot, import (ImageMagick).
set -eu

snap="${1:?usage: smoke.sh SNAP [SCREENSHOT]}"
shot="${2:-}"

fail() {
    echo "::error::$*" >&2
    [ ! -f "$log" ] || sed 's/^/    /' "$log" >&2
    exit 1
}

log="$(mktemp)"

if [ -z "${SMOKE_INNER:-}" ]; then
    sudo snap install --dangerous --classic "$snap"
    # A display and a session bus of its own, for this script again.
    SMOKE_INNER=1 exec dbus-run-session -- xvfb-run -a -s "-screen 0 1440x900x24" \
        sh "$0" "$snap" "$shot"
fi

/snap/bin/srelens > "$log" 2>&1 < /dev/null &

# WebKitGTK starts a process for the page. Seeing one says that srelens
# started and opened its window. It must have loaded the snap's own WebKit: on
# a machine that has WebKitGTK, a broken snap would quietly borrow that one.
web=""
i=0
while [ "$i" -lt 60 ] && [ -z "$web" ]; do
    sleep 1
    i=$((i + 1))
    web="$(pgrep -x WebKitWebProces || true)"
done
[ -n "$web" ] || fail "srelens opened no page within 60 s"
sleep 5
webkit="$(grep -o '/.*libwebkit2gtk.*' "/proc/$(echo "$web" | head -n 1)/maps" | sort -u)"
case "$webkit" in
    /snap/srelens/*) ;;
    *) fail "the page loaded '$webkit', not the snap's WebKit" ;;
esac

main="$(pgrep -x srelens | head -n 1)"
[ -n "$main" ] || fail "srelens is not running"
if tr '\0' '\n' < "/proc/$main/environ" | grep -E '^(LD_LIBRARY_PATH|PYTHONPATH|APPIMAGE)='; then
    fail "srelens, and so every tool it starts, inherits the variables above"
fi

kill -0 "$main" || fail "srelens stopped after opening its window"
[ -z "$shot" ] || import -window root "$shot"
kill "$main"
echo "OK: the installed snap opens its window with its own WebKit"
