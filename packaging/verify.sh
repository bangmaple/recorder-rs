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
# verify_glibc MAX DIR: no ELF file under DIR may need a glibc newer than MAX (else it does not start on such a system).
verify_glibc() {
  local f need seen=0
  while IFS= read -r -d '' f; do
    [ "$(head -c4 "$f")" = $'\x7fELF' ] || continue
    seen=1
    need=$(readelf -V -W "$f" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/GLIBC_//' | sort -V | tail -1) || true
    [ -z "$need" ] || [ "$(printf '%s\n%s\n' "$need" "$1" | sort -V | tail -1)" = "$1" ] ||
      { echo "$f needs glibc $need, newer than the floor $1" >&2; return 1; }
  done < <(find "$2" -type f -print0 2>/dev/null)
  [ "$seen" = 1 ] || { echo "no program found under $2" >&2; return 1; }
}
verify_sum() {
  local want got
  want=$(awk -v n="$3" '{ sub(/\r$/, "") } $1 !~ /^#/ && $2 == n { print $1; exit }' "$1")
  [[ $want =~ ^[0-9a-f]{64}$ ]] || { echo "$1 has no real SHA-256 for $3: fill it in from the publisher's checksum" >&2; return 1; }
  got=$(sha256sum < "$2")
  [ "${got%% *}" = "$want" ] || { echo "$2: SHA-256 does not match $3 in $1" >&2; return 1; }
}
