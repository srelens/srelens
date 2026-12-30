#!/bin/sh
# Whether a screenshot shows srelens' own page: shows-ui.sh IMAGE
#
# Reads the text in it. Every first screen names srelens; an empty window, a
# crashed page and WebKit's error page do not. Needs convert and tesseract.
set -eu

# Dark theme, small type: inverted and enlarged, tesseract reads it reliably.
convert "${1:?usage: shows-ui.sh IMAGE}" -colorspace Gray -negate -resize 200% png:- |
    tesseract - - 2> /dev/null | grep -qi srelens
