#!/usr/bin/env bash
# Starts srelens inside the snap. The AppImage's own AppRun would do, except
# that it exports LD_LIBRARY_PATH and PYTHONPATH, and every tool srelens runs
# (kubectl, aws, gcloud) would load the snap's libraries instead of its own.
# srelens finds its libraries by RUNPATH, which build.sh completes.
set -e

# Never inherited: the hook keeps an APPDIR it finds, and srelens reads
# APPIMAGE as "I am an AppImage".
unset APPIMAGE
export APPDIR="$SNAP"
# shellcheck source=/dev/null
source "$SNAP/apprun-hooks/linuxdeploy-plugin-gtk.sh"

# WebKitGTK looks for its helper processes relative to usr/.
cd "$SNAP/usr"
exec "$SNAP/usr/bin/srelens" "$@"
