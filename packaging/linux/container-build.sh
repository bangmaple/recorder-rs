#!/usr/bin/env bash
# Builds the AppImage inside an old distribution, with this host's Rust toolchain and cargo registry mounted in (no
# Rust download; crates stay offline). Downloads nothing unless ALLOW_DOWNLOAD=1, which lets it build the image once.
#   [ALLOW_DOWNLOAD=1 IMAGE=recorder-pkg:22.04 GLIBC_MAX=2.35] container-build.sh WORK_DIR DOWNLOADS_DIR NOTICES OUT_DIR
# WORK_DIR: cargo target and home (kept between runs). DOWNLOADS_DIR: the codecs-lane downloads (linux-x64/extracted,
# appimage, fonts). NOTICES: packaging/notices.py output for x86_64-unknown-linux-gnu.
# SPA_INCLUDE: newer SPA headers than the image's, from this host (default /usr/include/spa-0.2). The libspa crate
# does not compile against PipeWire 0.3.48 (Ubuntu 22.04). SPA is headers only (inline code), so the AppImage still
# links the image's libpipewire and keeps its glibc floor.
set -euo pipefail
[ $# -eq 4 ] || { sed -n '2,9p' "$0" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd); repo=$(cd "$here/../.." && pwd)
mkdir -p "$1" "$4"
work=$(cd "$1" && pwd) dl=$(cd "$2" && pwd) out=$(cd "$4" && pwd)
notices=$(cd "$(dirname "$3")" && pwd)/${3##*/}
image=${IMAGE:-recorder-pkg:22.04}
podman=${PODMAN:-podman}
if ! "$podman" image exists "$image"; then
  [ "${ALLOW_DOWNLOAD:-}" = 1 ] || { echo "image $image is not here; building it downloads the base image and apt packages: set ALLOW_DOWNLOAD=1" >&2; exit 3; }
  "$podman" build -t "$image" -f "$here/Containerfile" "$here"
fi
toolchain=$(rustc --print sysroot)
registry=${CARGO_HOME:-$HOME/.cargo}/registry
mkdir -p "$work/cargo/registry" "$work/target"
spa=${SPA_INCLUDE:-/usr/include/spa-0.2}
[ -d "$spa/spa" ] || { echo "no SPA headers in $spa (pipewire development headers 1.x): set SPA_INCLUDE" >&2; exit 2; }
exec "$podman" run --rm --network=none --security-opt label=disable \
  -v "$repo:/src:ro" -v "$toolchain:/rust:ro" -v "$registry:/work/cargo/registry" -v "$work:/work" \
  -v "$dl:/dl:ro" -v "$notices:/notices.txt:ro" -v "$out:/out" \
  -v "$spa:/usr/include/spa-0.2:ro" \
  -e CARGO_HOME=/work/cargo -e CARGO_TARGET_DIR=/work/target -e CARGO_INCREMENTAL=0 -e "GLIBC_MAX=${GLIBC_MAX:-2.35}" \
  "$image" bash -euc '
    export PATH=/rust/bin:$PATH
    cd /src
    . packaging/remap.sh; remap_paths /src
    RECORDER_NOTICES=/notices.txt cargo build --release --locked --offline --features gpui-ui,mcp,remote --bin recorder-gpui --bin recorder-mcp
    ff=$(echo /dl/linux-x64/extracted/*/bin)
    cp /dl/appimage/appimagetool-x86_64.AppImage /tmp/appimagetool; chmod +x /tmp/appimagetool # downloads are not executable
    APPIMAGE_EXTRACT_AND_RUN=1 MCP=/work/target/release/recorder-mcp RUNTIME=/dl/appimage/runtime-x86_64 FONTS_DIR=/dl/fonts NOTICES=/notices.txt \
      PACTL=/usr/bin/pactl PAREC=/usr/bin/parec packaging/linux/appimage.sh /work/target/release/recorder-gpui \
      "$ff/ffmpeg" "$ff/ffprobe" /tmp/appimagetool /out/recorder-rs-x86_64.AppImage
  '
