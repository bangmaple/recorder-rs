# Sourced by appimage.sh. collect_licences DIR FILE...: for each distribution file copied into the AppImage, print its
# package, version, source package and the licence files of that package (copied from this system). DIR is scratch.
# A file with no package or no licence file on disk fails. PKG_TOOL=rpm|dpkg (found by itself), ROOT for the tests.
collect_licences() {
  local out=$1 tool f real info pkg ver src p n text files
  shift
  tool=${PKG_TOOL:-}
  [ -n "$tool" ] || { if command -v rpm >/dev/null; then tool=rpm; else tool=dpkg; fi; }
  mkdir -p "$out"
  printf '\n%s\nLibraries and programs copied from the Linux distribution this AppImage was built on\n' "$(printf '=%.0s' {1..100})"
  printf 'Their sources are the distribution'\''s source packages named below; offer them beside the AppImage.\n'
  for f in "$@"; do
    real=$(readlink -f "$f")
    if [ "$tool" = rpm ]; then
      info=$(rpm -qf --qf '%{NAME} %{VERSION}-%{RELEASE} %{SOURCERPM}\n' "$real") || { echo "$f belongs to no package" >&2; return 1; }
    else
      # a merged /usr may have the file recorded without the /usr prefix
      p=$(dpkg-query -S "$real" 2>/dev/null || dpkg-query -S "${real#/usr}" 2>/dev/null) || { echo "$f belongs to no package" >&2; return 1; }
      p=${p%%: *}
      info=$(dpkg-query -W -f '${Package} ${Version} ${source:Package}\n' "$p") || return 1
    fi
    read -r pkg ver src <<<"$info"
    [ ! -e "$out/$pkg" ] || continue
    : > "$out/$pkg"
    if [ "$tool" = rpm ]; then
      files=$(rpm -qL "$pkg" | grep '^/' || true)
      # older packages ship the text as documentation, not marked as a licence
      [ -n "$files" ] || files=$(rpm -ql "$pkg" | grep -E '^/usr/share/doc/.*/(COPYING|LICEN[SC]E|COPYRIGHT)[^/]*$' || true)
      if [ -z "$files" ]; then # some subpackages leave the licence files to a sibling from the same source
        files=$(rpm -qa --qf '%{NAME} %{SOURCERPM}\n' | awk -v s="$src" '$2 == s { print $1 }' |
          while read -r n; do rpm -qL "$n" | grep '^/' || true; done | sort -u)
      fi
    else
      files=${ROOT:-}/usr/share/doc/$pkg/copyright
      [ -f "$files" ] || files=
    fi
    [ -n "$files" ] || { echo "no licence file on disk for package $pkg ($f)" >&2; return 1; }
    printf '\n%s\n%s %s (source package %s)\n' "$(printf -- '-%.0s' {1..100})" "$pkg" "$ver" "$src"
    while IFS= read -r text; do
      printf '\n--- %s\n' "$text"; cat "$text" || return 1
      # Debian copyright files name the common texts instead of repeating them
      if [ "$tool" = dpkg ]; then
        for n in $(grep -oE 'common-licenses/[A-Za-z0-9.+-]*[A-Za-z0-9+]' "$text" | sed 's,.*/,,' | sort -u); do
          [ -e "$out/common-$n" ] || { : > "$out/common-$n"; printf '\n--- common-licenses/%s\n' "$n"; cat "${ROOT:-}/usr/share/common-licenses/$n" || return 1; }
        done
      fi
    done <<<"$files"
  done
}
