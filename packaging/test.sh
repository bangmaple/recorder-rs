#!/usr/bin/env bash
# Runs the three packaging scripts on fake payloads (no real ffmpeg, appimagetool or cargo needed).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
fake() { printf '#!/bin/sh\n%s\n' "$2" > "$1"; chmod +x "$1"; }
for f in recorder-gpui ffprobe pactl; do fake "$t/$f" "echo $f \"\$@\""; done
# ffmpeg answers -filters with the filters the app needs (ass comes from --enable-libass)
fake "$t/ffmpeg" 'case "$*" in *-filters*) printf "%s\n" " T.. ass  V->V" " T.. freezedetect  A->A" " T.. silencedetect  A->A";; *) echo ffmpeg "$@";; esac'
# stands in for appimagetool: records its arguments and keeps the AppDir for the checks below
fake "$t/appimagetool" 'echo "$@" > '"$t"'/tool.args; for a; do [ -d "$a" ] && cp -a "$a" '"$t"'/AppDir; done; eval "touch \"\${$#}\""'
touch "$t/runtime"
# the fonts stand in for the Noto files and their licence text
mkdir "$t/fonts"; for f in NotoSans-Regular.ttf NotoSansThai-Regular.ttf NotoSansCJK-Regular.ttc OFL.txt; do echo "$f" > "$t/fonts/$f"; done
export FONTS_DIR="$t/fonts"
# the scripts run from a copy, so its SHA256SUMS can list the fakes
cp -a "$here" "$t/packaging"; here=$t/packaging
sum() { local s; s=$(sha256sum < "$1"); echo "${s%% *}  ${2:-${1##*/}}"; }
fake "$t/otool" 'printf "x:\n\t/usr/lib/libSystem.B.dylib (v)\n"'
export OTOOL="$t/otool"

# the checked-in lists do not name the fakes: nothing is accepted, and ldd never sees an unverified file
fake "$t/ldd" 'echo "$@" >> '"$t"'/ldd.args'
if PATH="$t:$PATH" RUNTIME="$t/runtime" "$here/linux/appimage.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/appimagetool" "$t/x" 2>/dev/null; then echo "an unlisted program was accepted"; exit 1; fi
test ! -e "$t/ldd.args"; rm "$t/ldd"
{ for f in ffmpeg ffprobe pactl; do sum "$t/$f"; done
  for f in NotoSans-Regular.ttf NotoSansThai-Regular.ttf NotoSansCJK-Regular.ttc OFL.txt; do sum "$t/fonts/$f" "$f"; done; } > "$here/linux/SHA256SUMS"

RUNTIME="$t/runtime" PACTL="$t/pactl" "$here/linux/appimage.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/appimagetool" "$t/out.AppImage"
for f in usr/bin/recorder-gpui usr/bin/ffmpeg usr/bin/ffprobe usr/bin/pactl usr/libexec/ffmpeg AppRun; do test -x "$t/AppDir/$f"; done
for f in NotoSans-Regular.ttf NotoSansThai-Regular.ttf NotoSansCJK-Regular.ttc OFL.txt; do test -f "$t/AppDir/usr/share/recorder-rs/fonts/$f"; done
test -f "$t/AppDir/rs.recorder.Gpui.desktop"; test -f "$t/AppDir/recorder-rs.svg"; test -f "$t/out.AppImage"
grep -q -- "--runtime-file $t/runtime" "$t/tool.args"
[ "$("$t/AppDir/AppRun" --status)" = "recorder-gpui --status" ]
[ "$("$t/AppDir/usr/bin/ffmpeg" -version)" = "ffmpeg -version" ]
# without a runtime file appimagetool would download one: refused
if "$here/linux/appimage.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/appimagetool" "$t/x" 2>/dev/null; then echo "no RUNTIME was accepted"; exit 1; fi
# without a fonts folder the AppImage would ship no captions fonts: refused
if env -u FONTS_DIR RUNTIME="$t/runtime" "$here/linux/appimage.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/appimagetool" "$t/x" 2>/dev/null; then echo "no FONTS_DIR was accepted"; exit 1; fi
# a font that differs from SHA256SUMS is refused
echo changed > "$t/fonts/NotoSans-Regular.ttf"
if RUNTIME="$t/runtime" "$here/linux/appimage.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/appimagetool" "$t/x" 2>/dev/null; then echo "a font with a wrong SHA-256 was accepted"; exit 1; fi
echo NotoSans-Regular.ttf > "$t/fonts/NotoSans-Regular.ttf"
# an ffmpeg without the ass filter (no --enable-libass) is refused by verify.sh
fake "$t/ffmpeg-noass" 'printf "%s\n" " T.. freezedetect  A->A" " T.. silencedetect  A->A"'
if (. "$here/verify.sh"; verify_filters "$t/ffmpeg-noass") 2>/dev/null; then echo "an ffmpeg without the ass filter was accepted"; exit 1; fi

"$here/macos/app.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t"
app="$t/Recorder.app/Contents"
for f in recorder-gpui ffmpeg ffprobe; do test -x "$app/MacOS/$f"; done
for bad in 'exit 1' 'printf "x:\n\t/opt/homebrew/lib/a.dylib (v)\n"'; do
  fake "$t/otool" "$bad"; mkdir "$t/mac"
  if "$here/macos/app.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/mac" >/dev/null 2>&1; then echo "bad dependencies accepted: $bad"; exit 1; fi
  rm -rf "$t/mac"
done
if OTOOL="$t/none" "$here/macos/app.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/mac" >/dev/null 2>&1; then echo "no otool was accepted"; exit 1; fi
grep -A1 CFBundleExecutable "$app/Info.plist" | grep -q '<string>recorder-gpui</string>'

mkdir "$t/payload"; touch "$t/payload/ffmpeg.exe" "$t/payload/ffprobe.exe"
fake "$t/cargo" 'echo "$@" > '"$t"'/cargo.args; echo "$RECORDER_FFMPEG_PAYLOAD|$RUSTFLAGS" > '"$t"'/cargo.env'
refused() { if CARGO="$t/cargo" "$here/windows/build.sh" "$t/payload" >/dev/null 2>&1; then echo "accepted: $1"; exit 1; fi; test ! -e "$t/cargo.args"; }
refused "a placeholder hash"
for f in ffmpeg.exe ffprobe.exe; do sum "$t/payload/$f"; done > "$here/windows/SHA256SUMS"
touch "$t/payload/version.dll"; sum "$t/payload/version.dll" >> "$here/windows/SHA256SUMS"; refused "a system DLL name"
rm "$t/payload/version.dll"
touch "$t/payload/avutil-60.dll"; refused "an unlisted DLL"
sum "$t/payload/avutil-60.dll" >> "$here/windows/SHA256SUMS"
echo changed > "$t/payload/ffprobe.exe"; refused "a changed file"
: > "$t/payload/ffprobe.exe"
CARGO="$t/cargo" TARGET=x86_64-pc-windows-msvc "$here/windows/build.sh" "$t/payload"
grep -q -- '--release --locked --target x86_64-pc-windows-msvc --bin recorder-gpui --features gpui-ui,embed-ffmpeg' "$t/cargo.args"
grep -q "payload|.*+crt-static" "$t/cargo.env"
if CARGO="$t/cargo" "$here/windows/build.sh" "$t" 2>/dev/null; then echo "a folder without ffmpeg.exe was accepted"; exit 1; fi
echo "packaging: ok"
