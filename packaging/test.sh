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
fake "$t/recorder-mcp" 'echo recorder-mcp "$@"'; export MCP="$t/recorder-mcp"
echo "the notices" > "$t/notices.txt"; export NOTICES="$t/notices.txt"
python3 -I -B "$here/test_notices.py" 2>/dev/null || { python3 -I -B "$here/test_notices.py"; exit 1; }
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
[ "$("$t/AppDir/AppRun" --mcp --x)" = "recorder-mcp --x" ]
[ "$("$t/AppDir/usr/bin/ffmpeg" -version)" = "ffmpeg -version" ]
grep -q "the notices" "$t/AppDir/usr/share/recorder-rs/THIRD-PARTY-NOTICES.txt"
# without the licence notices nothing is built
if env -u NOTICES RUNTIME="$t/runtime" "$here/linux/appimage.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/appimagetool" "$t/x" 2>/dev/null; then echo "no NOTICES was accepted"; exit 1; fi
# glibc floor: a program that needs a newer glibc than GLIBC_MAX stops the build
fake "$t/readelf" 'printf "  0x0010:   Name: GLIBC_2.9\n  0x0020:   Name: GLIBC_2.34  Flags: none\n"'
mkdir "$t/elf"; printf '\177ELF' > "$t/elf/prog"
(. "$here/verify.sh"; PATH="$t:$PATH" verify_glibc 2.34 "$t/elf") || { echo "glibc 2.34 was refused at floor 2.34"; exit 1; }
if (. "$here/verify.sh"; PATH="$t:$PATH" verify_glibc 2.31 "$t/elf") 2>/dev/null; then echo "glibc 2.34 passed a 2.31 floor"; exit 1; fi
if (. "$here/verify.sh"; PATH="$t:$PATH" verify_glibc 2.35 "$t/none") 2>/dev/null; then echo "a missing folder passed the floor check"; exit 1; fi
rm "$t/readelf"
# licences of the distribution files copied into the AppImage (rpm and dpkg hosts)
echo "LGPL TEXT" > "$t/COPYING.LIB"
fake "$t/rpm" 'case "$*" in *-qa*) printf "pulse-utils pulse.src.rpm\npulse-libs pulse.src.rpm\n";; *-qf*) echo "pulse-utils 17.0-1 pulse.src.rpm";; *pulse-libs*) echo '"$t"'/COPYING.LIB;; esac'
(PATH="$t:$PATH"; . "$here/linux/syslicences.sh"; mkdir "$t/lic-rpm"; collect_licences "$t/lic-rpm" "$t/pactl") > "$t/pk-rpm"
grep -q "pulse-utils 17.0-1 (source package pulse.src.rpm)" "$t/pk-rpm"; grep -q "LGPL TEXT" "$t/pk-rpm"
fake "$t/dpkg-query" 'case "$*" in *-S*) echo "libfoo1:amd64: /x";; *) echo "libfoo1 1.2-3 foo";; esac'
mkdir -p "$t/root/usr/share/doc/libfoo1" "$t/root/usr/share/common-licenses"
echo "Copyright: foo; see common-licenses/LGPL-2.1" > "$t/root/usr/share/doc/libfoo1/copyright"; echo "THE LGPL" > "$t/root/usr/share/common-licenses/LGPL-2.1"
(PATH="$t:$PATH"; . "$here/linux/syslicences.sh"; PKG_TOOL=dpkg ROOT="$t/root" collect_licences "$t/lic-deb" "$t/pactl") > "$t/pk-deb"
grep -q "libfoo1 1.2-3 (source package foo)" "$t/pk-deb"; grep -q "Copyright: foo" "$t/pk-deb"; grep -q "THE LGPL" "$t/pk-deb"
# a file with no licence on disk stops the build
rm "$t/root/usr/share/doc/libfoo1/copyright"
if (PATH="$t:$PATH"; . "$here/linux/syslicences.sh"; PKG_TOOL=dpkg ROOT="$t/root" collect_licences "$t/lic2" "$t/pactl") >/dev/null 2>&1; then echo "a package without a licence file was accepted"; exit 1; fi
rm "$t/rpm" "$t/dpkg-query"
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
grep -q "the notices" "$app/Resources/THIRD-PARTY-NOTICES.txt"
if env -u NOTICES "$here/macos/app.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/mac0" >/dev/null 2>&1; then echo "macOS: no NOTICES was accepted"; exit 1; fi
for bad in 'exit 1' 'printf "x:\n\t/opt/homebrew/lib/a.dylib (v)\n"'; do
  fake "$t/otool" "$bad"; mkdir "$t/mac"
  if "$here/macos/app.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/mac" >/dev/null 2>&1; then echo "bad dependencies accepted: $bad"; exit 1; fi
  rm -rf "$t/mac"
done
if OTOOL="$t/none" "$here/macos/app.sh" "$t/recorder-gpui" "$t/ffmpeg" "$t/ffprobe" "$t/mac" >/dev/null 2>&1; then echo "no otool was accepted"; exit 1; fi
grep -A1 CFBundleExecutable "$app/Info.plist" | grep -q '<string>recorder-gpui</string>'

mkdir "$t/payload"; touch "$t/payload/ffmpeg.exe" "$t/payload/ffprobe.exe"
fake "$t/cargo" 'echo "$@" >> '"$t"'/cargo.args; echo "$RECORDER_FFMPEG_PAYLOAD|$CARGO_ENCODED_RUSTFLAGS|$RECORDER_NOTICES" >> '"$t"'/cargo.env'
refused() { if CARGO="$t/cargo" "$here/windows/build.sh" "$t/payload" >/dev/null 2>&1; then echo "accepted: $1"; exit 1; fi; test ! -e "$t/cargo.args"; }
refused "a placeholder hash"
for f in ffmpeg.exe ffprobe.exe; do sum "$t/payload/$f"; done > "$here/windows/SHA256SUMS"
touch "$t/payload/version.dll"; sum "$t/payload/version.dll" >> "$here/windows/SHA256SUMS"; refused "a system DLL name"
rm "$t/payload/version.dll"
touch "$t/payload/avutil-60.dll"; refused "an unlisted DLL"
sum "$t/payload/avutil-60.dll" >> "$here/windows/SHA256SUMS"
echo changed > "$t/payload/ffprobe.exe"; refused "a changed file"
: > "$t/payload/ffprobe.exe"
if env -u NOTICES CARGO="$t/cargo" "$here/windows/build.sh" "$t/payload" >/dev/null 2>&1; then echo "windows: no NOTICES was accepted"; exit 1; fi; test ! -e "$t/cargo.args"
CARGO="$t/cargo" TARGET=x86_64-pc-windows-msvc "$here/windows/build.sh" "$t/payload"
grep -q -- '--release --locked --target x86_64-pc-windows-msvc --bin recorder-gpui --features gpui-ui,remote,embed-ffmpeg' "$t/cargo.args"
grep -q -- '--release --locked --target x86_64-pc-windows-msvc --bin recorder-mcp --features mcp' "$t/cargo.args"
grep -q "payload|.*+crt-static|.*notices.txt" "$t/cargo.env"
grep -q -- "--remap-path-prefix=.*=/src" "$t/cargo.env"
if CARGO="$t/cargo" "$here/windows/build.sh" "$t" 2>/dev/null; then echo "a folder without ffmpeg.exe was accepted"; exit 1; fi
# the old-distribution build never downloads an image unasked
fake "$t/podman" 'echo "$@" >> '"$t"'/podman.args; [ "$1 $2" != "image exists" ]'
rc=0; PODMAN="$t/podman" "$here/linux/container-build.sh" "$t/work" "$t" "$t/notices.txt" "$t/cout" 2>/dev/null || rc=$?
[ "$rc" = 3 ]; if grep -qE '^(build|run|pull)' "$t/podman.args"; then echo "container-build downloaded without permission"; exit 1; fi
grep -q -- '--features gpui-ui,mcp,remote --bin recorder-gpui' "$here/linux/container-build.sh"
echo "packaging: ok"
