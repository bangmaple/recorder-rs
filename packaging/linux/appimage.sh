#!/usr/bin/env bash
# One AppImage holding the app, ffmpeg and ffprobe. Downloads nothing: every input is a local file, and the
# downloaded programs and the fonts must match SHA256SUMS beside this script.
#   RUNTIME=runtime-x86_64 FONTS_DIR=dir [PACTL=.. PAREC=..] appimage.sh APP FFMPEG FFPROBE APPIMAGETOOL OUT
# FONTS_DIR holds NotoSans-Regular.ttf, NotoSansThai-Regular.ttf, NotoSansCJK-Regular.ttc and OFL.txt (captions).
# FFMPEG must be built with --enable-libass (the ass filter burns captions); verify.sh checks it.
set -euo pipefail
[ $# -eq 5 ] || { sed -n '2,4p' "$0" >&2; exit 2; }
app=$1 ffmpeg=$2 ffprobe=$3 tool=$4 out=$5
here=$(cd "$(dirname "$0")" && pwd)
. "$here/../verify.sh"
# appimagetool downloads the runtime when it is not given one
[ -f "${RUNTIME:-}" ] || { echo "set RUNTIME to a local type2 runtime file" >&2; exit 2; }
[ -d "${FONTS_DIR:-}" ] || { echo "set FONTS_DIR to a local folder with the fonts listed in SHA256SUMS" >&2; exit 2; }
t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
dir="$t/AppDir"; bin="$dir/usr/bin"; lib="$dir/usr/lib"
libexec="$dir/usr/libexec"
mkdir -p "$bin" "$lib" "$libexec"
name=$(basename "$app")
install -m755 "$app" "$bin/$name"
# helper NAME SOURCE: the program goes to usr/libexec; usr/bin/NAME (where the app looks first, src/platform/tools.rs)
# gives it the bundled libraries, so the app itself can hand host programs the host's LD_LIBRARY_PATH.
helper() {
  install -m755 "$2" "$libexec/$1"
  cat > "$bin/$1" <<WRAP
#!/bin/sh
d=\$(dirname "\$(readlink -f "\$0")")
if [ -n "\$(ls -A "\$d/../lib")" ]; then export LD_LIBRARY_PATH="\$d/../lib\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}"; fi
exec "\$d/../libexec/$1" "\$@"
WRAP
  chmod 755 "$bin/$1"
}
# checked on the copy that ships, and before ldd (which can run code from the file it reads)
helper ffmpeg "$ffmpeg"
helper ffprobe "$ffprobe"
for n in ffmpeg ffprobe; do verify_sum "$here/SHA256SUMS" "$libexec/$n" "$n"; done
verify_filters "$libexec/ffmpeg"
for src in "pactl=${PACTL:-}" "parec=${PAREC:-}"; do
  n=${src%%=*} src=${src#*=}
  [ -n "$src" ] || continue
  helper "$n" "$src"
  # the distribution's own copy (owned by root) changes with every update; anything else must be listed
  [ "$(stat -L -c %u "$src")" = 0 ] || verify_sum "$here/SHA256SUMS" "$libexec/$n" "$n"
done

# Libraries that must be the host's: glibc, the C++ runtime, GPU drivers and loaders, the display server, PipeWire
# (it has to match the host daemon and load its plugins) and fontconfig/freetype (the host's fonts).
host='^(ld-linux|lib(c|m|mvec|dl|rt|pthread|resolv|gcc_s|stdc\+\+|GL|GLX|GLdispatch|EGL|OpenGL|vulkan|drm|gbm|va|va-drm|va-x11|wayland-[a-z]+|pipewire-0\.3|X11|X11-xcb|xcb|fontconfig|freetype|z)\.so|libnvidia)'
for b in "$bin/$name" "$libexec"/*; do
  # a static binary or a script has no list: ldd then fails, which is fine
  { ldd "$b" 2>/dev/null || true; } | awk '$2 == "=>" && $3 ~ /^\// { print $1, $3 }' | while read -r so path; do
    [[ $so =~ $host ]] || cp -Ln "$path" "$lib/$so"
  done
done

install -m644 "$here/recorder-rs.svg" "$dir/recorder-rs.svg"
# caption fonts (OFL): copied, then checked on the copy that ships; a missing or changed file stops the build
fonts="$dir/usr/share/recorder-rs/fonts"; mkdir -p "$fonts"
for n in NotoSans-Regular.ttf NotoSansThai-Regular.ttf NotoSansCJK-Regular.ttc OFL.txt; do
  install -m644 "$FONTS_DIR/$n" "$fonts/$n"
  verify_sum "$here/SHA256SUMS" "$fonts/$n" "$n"
done
sed "s/^Exec=.*/Exec=$name/" "$here/rs.recorder.Gpui.desktop" > "$dir/rs.recorder.Gpui.desktop"
cat > "$dir/AppRun" <<RUN
#!/bin/sh
d=\$(dirname "\$(readlink -f "\$0")")
if [ -n "\$(ls -A "\$d/usr/lib")" ]; then
  export RECORDER_HOST_LD_LIBRARY_PATH="\${LD_LIBRARY_PATH-}" # the app restores it for the programs it starts
  export LD_LIBRARY_PATH="\$d/usr/lib\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}"
fi
exec "\$d/usr/bin/$name" "\$@"
RUN
chmod +x "$dir/AppRun"
ARCH=${ARCH:-x86_64} "$tool" --runtime-file "$RUNTIME" "$dir" "$out"
