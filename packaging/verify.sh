# Sourced by the packaging scripts. verify_sum SUMS FILE NAME: FILE must have the SHA-256 that SUMS records for NAME.
# Anything else (no SUMS, no line, a placeholder, another hash) fails.
verify_sum() {
  local want got
  want=$(awk -v n="$3" '{ sub(/\r$/, "") } $1 !~ /^#/ && $2 == n { print $1; exit }' "$1")
  [[ $want =~ ^[0-9a-f]{64}$ ]] || { echo "$1 has no real SHA-256 for $3: fill it in from the publisher's checksum" >&2; return 1; }
  got=$(sha256sum < "$2")
  [ "${got%% *}" = "$want" ] || { echo "$2: SHA-256 does not match $3 in $1" >&2; return 1; }
}
