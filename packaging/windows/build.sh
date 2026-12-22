#!/usr/bin/env bash
# One recorder .exe with ffmpeg and ffprobe inside and a static C runtime. Downloads nothing.
#   [BIN=recorder-gpui|recorder-rs] [TARGET=x86_64-pc-windows-msvc] build.sh PAYLOAD_DIR
# PAYLOAD_DIR holds ffmpeg.exe, ffprobe.exe and, for a shared ffmpeg build, its DLLs: every file in it is embedded, so each must
# be an ffmpeg file name and match SHA256SUMS beside this script.
# Runs in Git Bash on Windows, or cross builds from Linux (TARGET=x86_64-pc-windows-gnu).
set -euo pipefail
[ $# -eq 1 ] || { sed -n '2,6p' "$0" >&2; exit 2; }
payload=$(cd "$1" && pwd)
for f in ffmpeg.exe ffprobe.exe; do [ -f "$payload/$f" ] || { echo "$payload/$f is missing" >&2; exit 2; }; done
here=$(cd "$(dirname "$0")" && pwd)
. "$here/../verify.sh"
shopt -s nullglob dotglob
for f in "$payload"/*; do
  [ -f "$f" ] || continue
  n=${f##*/}
  [[ $n =~ ^(ffmpeg\.exe|ffprobe\.exe|(avcodec|avdevice|avfilter|avformat|avutil|swresample|swscale|postproc)-[0-9]+\.dll)$ ]] ||
    { echo "$f is not a file an ffmpeg build ships" >&2; exit 2; }
  verify_sum "$here/SHA256SUMS" "$f" "$n"
done
case "$(uname -s)" in MINGW*|MSYS*) payload=$(cygpath -w "$payload"); default=x86_64-pc-windows-msvc ;; *) default=x86_64-pc-windows-gnu ;; esac
target=${TARGET:-$default}
bin=${BIN:-recorder-gpui}
features=embed-ffmpeg
[ "$bin" != recorder-gpui ] || features=gpui-ui,embed-ffmpeg
cd "$here/../.."
RECORDER_FFMPEG_PAYLOAD="$payload" RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static" \
  ${CARGO:-cargo} build --release --locked --target "$target" --bin "$bin" --features "$features"
echo "built: ${CARGO_TARGET_DIR:-target}/$target/release/$bin.exe"
