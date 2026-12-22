#!/usr/bin/env bash
# Runs the three packaging scripts on fake payloads (no real ffmpeg, appimagetool or cargo needed).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
fake() { printf '#!/bin/sh\n%s\n' "$2" > "$1"; chmod +x "$1"; }
for f in recorder-gpui ffmpeg ffprobe pactl; do fake "$t/$f" "echo $f \"\$@\""; done
# stands in for appimagetool: records its arguments and keeps the AppDir for the checks below
fake "$t/appimagetool" 'echo "$@" > '"$t"'/tool.args; for a; do [ -d "$a" ] && cp -a "$a" '"$t"'/AppDir; done; eval "touch \"\${$#}\""'
touch "$t/runtime"

RUNTIME="$t/runtime" PACTL="$t/pactl" "$here/linux/appimage.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/appimagetool" "$t/out.AppImage"
for f in usr/bin/recorder-gpui usr/bin/ffmpeg usr/bin/ffprobe usr/bin/pactl AppRun; do test -x "$t/AppDir/$f"; done
test -f "$t/AppDir/recorder-rs.desktop"; test -f "$t/AppDir/recorder-rs.svg"; test -f "$t/out.AppImage"
grep -q -- "--runtime-file $t/runtime" "$t/tool.args"
[ "$("$t/AppDir/AppRun" --status)" = "recorder-gpui --status" ]
# without a runtime file appimagetool would download one: refused
if "$here/linux/appimage.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/appimagetool" "$t/x" 2>/dev/null; then echo "no RUNTIME was accepted"; exit 1; fi

"$here/macos/app.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t"
app="$t/Recorder.app/Contents"
for f in recorder-gpui ffmpeg ffprobe; do test -x "$app/MacOS/$f"; done
grep -A1 CFBundleExecutable "$app/Info.plist" | grep -q '<string>recorder-gpui</string>'

mkdir "$t/payload"; touch "$t/payload/ffmpeg.exe" "$t/payload/ffprobe.exe"
fake "$t/cargo" 'echo "$@" > '"$t"'/cargo.args; echo "$RECORDER_FFMPEG_PAYLOAD|$RUSTFLAGS" > '"$t"'/cargo.env'
CARGO="$t/cargo" TARGET=x86_64-pc-windows-msvc "$here/windows/build.sh" "$t/payload"
grep -q -- '--release --locked --target x86_64-pc-windows-msvc --bin recorder-gpui --features gpui-ui,embed-ffmpeg' "$t/cargo.args"
grep -q "payload|.*+crt-static" "$t/cargo.env"
if CARGO="$t/cargo" "$here/windows/build.sh" "$t" 2>/dev/null; then echo "a folder without ffmpeg.exe was accepted"; exit 1; fi
echo "packaging: ok"
