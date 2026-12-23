# Sourced by the packaging scripts. verify_sum SUMS FILE NAME: FILE must have the SHA-256 that SUMS records for NAME.
# Anything else (no SUMS, no line, a placeholder, another hash) fails.
# verify_filters FFMPEG: the build must list the filters the app uses: ass (captions, needs --enable-libass),
# freezedetect and silencedetect (the workflow checks).
verify_filters() {
  local list n
  list=$("$1" -hide_banner -filters 2>/dev/null) || { echo "$1 does not run" >&2; return 1; }
  for n in ass freezedetect silencedetect; do
    printf '%s\n' "$list" | awk -v n="$n" '$2 == n { f = 1 } END { exit !f }' || { echo "$1 has no $n filter (build ffmpeg with --enable-libass)" >&2; return 1; }
  done
}
verify_sum() {
  local want got
  want=$(awk -v n="$3" '{ sub(/\r$/, "") } $1 !~ /^#/ && $2 == n { print $1; exit }' "$1")
  [[ $want =~ ^[0-9a-f]{64}$ ]] || { echo "$1 has no real SHA-256 for $3: fill it in from the publisher's checksum" >&2; return 1; }
  got=$(sha256sum < "$2")
  [ "${got%% *}" = "$want" ] || { echo "$2: SHA-256 does not match $3 in $1" >&2; return 1; }
}
