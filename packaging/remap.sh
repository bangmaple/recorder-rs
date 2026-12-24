# Sourced by the release builds. remap_paths REPO: keep the build machine's folders (home, cargo, rustup, checkout, target)
# out of the binary. Sets CARGO_ENCODED_RUSTFLAGS (it replaces RUSTFLAGS and .cargo/config, so pass those in RUSTFLAGS)
# and, for gcc and clang, CFLAGS/CXXFLAGS (whisper.cpp puts __FILE__ into its asserts).
remap_paths() {
  local repo=$1 pair from to flags=() f
  # the last matching flag wins: general folders first
  for pair in "${HOME:-}=/home" "${CARGO_HOME:-${HOME:-}/.cargo}=/cargo" "${RUSTUP_HOME:-${HOME:-}/.rustup}=/rustup" \
    "$repo=/src" "${CARGO_TARGET_DIR:-$repo/target}=/target"; do
    from=${pair%=*} to=${pair##*=}
    [ -n "$from" ] && [ "$from" != / ] || continue
    command -v cygpath >/dev/null && from=$(cygpath -w "$from")
    flags+=("--remap-path-prefix=$from=$to")
    command -v cygpath >/dev/null || { CFLAGS="${CFLAGS:-} -ffile-prefix-map=$from=$to"; CXXFLAGS="${CXXFLAGS:-} -ffile-prefix-map=$from=$to"; }
  done
  for f in ${RUSTFLAGS:-}; do flags+=("$f"); done
  CARGO_ENCODED_RUSTFLAGS=$(IFS=$'\x1f'; echo "${flags[*]}")
  export CARGO_ENCODED_RUSTFLAGS CFLAGS CXXFLAGS
}
