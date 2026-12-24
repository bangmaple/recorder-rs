# Sourced by the release builds. remap_paths REPO: keep the build machine's folders (home, cargo, rustup, checkout, target)
# out of the binary. Sets CARGO_ENCODED_RUSTFLAGS (it replaces RUSTFLAGS and .cargo/config, so pass those in RUSTFLAGS)
# and, for the C++ of whisper.cpp (it puts __FILE__ into its asserts), CFLAGS/CXXFLAGS for gcc and clang, CL for MSVC (it cuts the folder off __FILE__).
remap_paths() {
  local repo=$1 pair from to flags=() f
  # the last matching flag wins: general folders first
  for pair in "${HOME:-}=/home" "${CARGO_HOME:-${HOME:-}/.cargo}=/cargo" "${RUSTUP_HOME:-${HOME:-}/.rustup}=/rustup" \
    "$repo=/src" "${CARGO_TARGET_DIR:-$repo/target}=/target"; do
    from=${pair%=*} to=${pair##*=}
    [ -n "$from" ] && [ "$from" != / ] || continue
    command -v cygpath >/dev/null && from=$(cygpath -w "$from")
    flags+=("--remap-path-prefix=$from=$to")
    if command -v cygpath >/dev/null; then CL="${CL:-} \"-d1trimfile:$from\\\\\""; fi
    command -v cygpath >/dev/null || { CFLAGS="${CFLAGS:-} -ffile-prefix-map=$from=$to"; CXXFLAGS="${CXXFLAGS:-} -ffile-prefix-map=$from=$to"; }
  done
  for f in ${RUSTFLAGS:-}; do flags+=("$f"); done
  CARGO_ENCODED_RUSTFLAGS=$(IFS=$'\x1f'; echo "${flags[*]}")
  export CARGO_ENCODED_RUSTFLAGS CFLAGS CXXFLAGS
  [ -z "${CL:-}" ] || export CL
}
