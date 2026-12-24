#!/usr/bin/env bash
# Recorder.app holding the app, ffmpeg and ffprobe (static builds). Downloads nothing.
#   app.sh APP FFMPEG FFPROBE OUT_DIR
set -euo pipefail
[ $# -eq 4 ] || { sed -n '2,3p' "$0" >&2; exit 2; }
app=$1 ffmpeg=$2 ffprobe=$3 out=$4
name=$(basename "$app")
c="$out/Recorder.app/Contents"
[ ! -e "$out/Recorder.app" ] || { echo "$out/Recorder.app already exists" >&2; exit 2; }
mkdir -p "$c/MacOS"
install -m755 "$app" "$c/MacOS/$name"
install -m755 "$ffmpeg" "$c/MacOS/ffmpeg"
install -m755 "$ffprobe" "$c/MacOS/ffprobe"
# a dynamic ffmpeg (Homebrew) would not start on a Mac without it
# fails closed: no otool, an otool error or any library outside macOS itself stops the build
deps=$("${OTOOL:-otool}" -L "$c/MacOS/ffmpeg" "$c/MacOS/ffprobe") || { echo "cannot check the ffmpeg/ffprobe libraries (otool)" >&2; exit 1; }
if grep -E '^[[:space:]]' <<<"$deps" | grep -Ev '^[[:space:]]+(/usr/lib/|/System/Library/)'; then
  echo "ffmpeg/ffprobe need libraries that are not part of macOS: use a static build" >&2; exit 1
fi
cat > "$c/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>$name</string>
  <key>CFBundleIdentifier</key>
  <string>com.bangmaple.recorder-rs</string>
  <key>CFBundleName</key>
  <string>Recorder</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Recorder records your microphone when you choose it as an audio source.</string>
  <key>NSAudioCaptureUsageDescription</key>
  <string>Recorder records the meeting app's sound, or the system's, when you choose it as an audio source.</string>
</dict>
</plist>
PLIST
# ad-hoc signature (on a Mac); a Developer ID signature and notarisation are the owner's step
if command -v codesign >/dev/null; then codesign --force --deep --sign - "$out/Recorder.app"; fi
