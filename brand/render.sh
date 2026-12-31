#!/usr/bin/env bash
# Needs chromium and ImageMagick.
set -euo pipefail
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

shoot() {
  chromium --headless=new --no-sandbox --hide-scrollbars --disable-gpu --allow-file-access-from-files \
    --user-data-dir="$tmp/profile" --virtual-time-budget=8000 \
    --window-size="$2" --screenshot="$tmp/$1.png" "file://$PWD/covers.html$3" 2>/dev/null
}

shoot cover 1920,800 ""
shoot social 1280,640 "#social"
shoot icon 512,512 "#icon"
for name in cover social; do
  convert "$tmp/$name.png" -strip -sampling-factor 4:4:4 -quality 92 "$name.jpg"
done
convert "$tmp/icon.png" -strip icon.png
