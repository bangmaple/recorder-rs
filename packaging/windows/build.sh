#!/usr/bin/env bash
# One recorder .exe with ffmpeg and ffprobe inside and a static C runtime, and recorder-mcp.exe (for AI agents) beside it. Downloads nothing.
#   NOTICES=file [BIN=recorder-gpui|recorder-rs] [TARGET=x86_64-pc-windows-msvc] build.sh PAYLOAD_DIR
# NOTICES is the file packaging/notices.py wrote for this target; it is compiled into the exe (About, Licences).
# PAYLOAD_DIR holds ffmpeg.exe, ffprobe.exe and, for a shared ffmpeg build, its DLLs: every file in it is embedded, so each must
# be an ffmpeg file name and match SHA256SUMS beside this script.
# Runs in Git Bash on Windows, or cross builds from Linux (TARGET=x86_64-pc-windows-gnu).
# Needs cmake and libclang for whisper.cpp: on Windows the copies of Visual Studio and LLVM are found if not set.
set -euo pipefail
[ $# -eq 1 ] || { sed -n '2,8p' "$0" >&2; exit 2; }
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
[ -s "${NOTICES:-}" ] || { echo "set NOTICES to the file packaging/notices.py wrote for $target" >&2; exit 2; }
notices=$(cd "$(dirname "$NOTICES")" && pwd)/${NOTICES##*/}
case "$(uname -s)" in MINGW*|MSYS*) notices=$(cygpath -w "$notices") ;; esac
bin=${BIN:-recorder-gpui}
features=embed-ffmpeg
[ "$bin" != recorder-gpui ] || features=gpui-ui,remote,embed-ffmpeg
cd "$here/../.."
case "$(uname -s)" in MINGW*|MSYS*)
  # whisper-rs-sys: without libclang it falls back to bindings made for another target
  export LIBCLANG_PATH=${LIBCLANG_PATH:-'C:\Program Files\LLVM\bin'}
  [ -f "$(cygpath -u "$LIBCLANG_PATH")/libclang.dll" ] || { echo "libclang.dll not found: install LLVM or set LIBCLANG_PATH" >&2; exit 2; }
  if ! command -v cmake >/dev/null; then
    vs=$("$(cygpath -u 'C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe')" -latest -products '*' -property installationPath | tr -d '\r')
    PATH="$PATH:$(cygpath -u "$vs")/Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin"
    command -v cmake >/dev/null || { echo "cmake not found" >&2; exit 2; }
  fi ;;
esac
. "$here/../remap.sh"
RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static"
remap_paths "$(pwd)"
RECORDER_FFMPEG_PAYLOAD="$payload" RECORDER_NOTICES="$notices" \
  ${CARGO:-cargo} build --release --locked --target "$target" --bin "$bin" --features "$features"
echo "built: ${CARGO_TARGET_DIR:-target}/$target/release/$bin.exe"
# the MCP server of the same build, shipped next to the app; built alone so it does not embed ffmpeg
${CARGO:-cargo} build --release --locked --target "$target" --bin recorder-mcp --features mcp
echo "built: ${CARGO_TARGET_DIR:-target}/$target/release/recorder-mcp.exe"
