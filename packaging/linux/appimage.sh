#!/usr/bin/env bash
# One AppImage holding the app, ffmpeg and ffprobe. Downloads nothing: every input is a local file.
#   RUNTIME=runtime-x86_64 [PACTL=.. PAREC=..] appimage.sh APP FFMPEG FFPROBE APPIMAGETOOL OUT
set -euo pipefail
[ $# -eq 5 ] || { sed -n '2,3p' "$0" >&2; exit 2; }
app=$1 ffmpeg=$2 ffprobe=$3 tool=$4 out=$5
here=$(cd "$(dirname "$0")" && pwd)
# appimagetool downloads the runtime when it is not given one
[ -f "${RUNTIME:-}" ] || { echo "set RUNTIME to a local type2 runtime file" >&2; exit 2; }
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
dir="$t/AppDir"; bin="$dir/usr/bin"; lib="$dir/usr/lib"
mkdir -p "$bin" "$lib"
name=$(basename "$app")
install -m755 "$app" "$bin/$name"
install -m755 "$ffmpeg" "$bin/ffmpeg"
install -m755 "$ffprobe" "$bin/ffprobe"
# the app finds programs beside itself before it looks on PATH (src/platform/tools.rs)
[ -z "${PACTL:-}" ] || install -m755 "$PACTL" "$bin/pactl"
[ -z "${PAREC:-}" ] || install -m755 "$PAREC" "$bin/parec"

# Libraries that must be the host's: glibc, the C++ runtime, GPU drivers and loaders, the display server, PipeWire
# (it has to match the host daemon and load its plugins) and fontconfig/freetype (the host's fonts).
host='^(ld-linux|lib(c|m|dl|rt|pthread|resolv|gcc_s|stdc\+\+|GL|GLX|GLdispatch|EGL|OpenGL|vulkan|drm|gbm|va|va-drm|va-x11|wayland-[a-z]+|pipewire-0\.3|X11|X11-xcb|xcb|fontconfig|freetype|z)\.so|libnvidia)'
for b in "$bin"/*; do
  # a static binary or a script has no list: ldd then fails, which is fine
  { ldd "$b" 2>/dev/null || true; } | awk '$2 == "=>" && $3 ~ /^\// { print $1, $3 }' | while read -r so path; do
    [[ $so =~ $host ]] || cp -Ln "$path" "$lib/$so"
  done
done

install -m644 "$here/recorder-rs.svg" "$dir/recorder-rs.svg"
sed "s/^Exec=.*/Exec=$name/" "$here/recorder-rs.desktop" > "$dir/recorder-rs.desktop"
cat > "$dir/AppRun" <<RUN
#!/bin/sh
d=\$(dirname "\$(readlink -f "\$0")")
if [ -n "\$(ls -A "\$d/usr/lib")" ]; then export LD_LIBRARY_PATH="\$d/usr/lib\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}"; fi
exec "\$d/usr/bin/$name" "\$@"
RUN
chmod +x "$dir/AppRun"
ARCH=${ARCH:-x86_64} "$tool" --runtime-file "$RUNTIME" "$dir" "$out"
