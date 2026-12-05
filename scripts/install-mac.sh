#!/bin/bash
# Replace the binary in /Applications/Course Share.app with the latest release
# build, re-sign it and open it. Signs with the stable "Course Share Local"
# identity when it exists (see setup-local-signing.sh) so macOS keeps the
# Downloads permission; otherwise falls back to an ad-hoc signature.
set -euo pipefail

APP="/Applications/Course Share.app"
BIN="${CARGO_TARGET_DIR:-/tmp/course/target}/release/course-share"
EXE="$APP/Contents/MacOS/course-share"

if [ "${1:-}" != "--force" ] && [ -n "$(find "$HOME/Downloads/CourseShare" -type f -newermt '-1 minutes' 2>/dev/null | head -1)" ]; then
    echo "有回放正在下载，先不替换（加 --force 强制）" >&2
    exit 2
fi

osascript -e 'quit app "Course Share"' 2>/dev/null || true
for _ in $(seq 1 20); do
    ps -A -o comm | grep -qxF "$EXE" || break
    sleep 0.5
done

cp "$BIN" "$EXE"
if security find-identity -p codesigning | grep -qF "Course Share Local"; then
    codesign --force --deep --sign "Course Share Local" "$APP"
else
    codesign --force --deep --sign - "$APP"
fi
open "$APP"
