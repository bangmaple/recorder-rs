# Releasing

The in-app updater downloads the program (`recorder-rs.exe`, or `recorder-rs-x86_64.AppImage` on Linux), its `.minisig` and `SHA256SUMS` from the latest GitHub release and checks the minisign signature against a public key compiled into the app. It stays off while `UPDATE_REPO` or `UPDATE_PUBKEY` in `src/update/mod.rs` is empty.

## One-time setup

1. Generate the key pair (minisign 0.12, `winget install jedisct1.minisign`):
   `minisign -G -E -p recorder-rs.pub -s recorder-rs.key` (set a password). `-E` asks for an Ed25519 key: Fedora's minisign
   defaults to a key type the app cannot verify. A minisign that rejects `-E` only makes Ed25519 keys: leave it out there.
2. Put line 2 of `recorder-rs.pub` (starts `RW`) into `UPDATE_PUBKEY`, and `<owner>/<repo>` into `UPDATE_REPO`.
3. In the repo secrets add `MINISIGN_KEY` (the full contents of `recorder-rs.key`) and `MINISIGN_PASSWORD`.
4. Back up `recorder-rs.key` and its password offline. Losing them means shipping a new build by hand.
5. Enable immutable releases in the repo settings, so a published release's assets cannot be swapped.
6. `.github/workflows/release.yml` pins `actions/checkout` to a commit and the minisign and ffmpeg zips to a SHA-256. Change a pin only after checking the new file (minisign: its `.minisig` and the public key in minisign's README).

`SHA256SUMS` must be ASCII with a line `<64 hex>  <program name>` per binary.

## Release

The public repository is an export of the development branch, so commit there, export, and tag in the export.

1. Set `version` in `Cargo.toml` to `X.Y.Z` and commit.
2. Tag `vX.Y.Z` in the public repository and push the tag. The workflow fails if the tag and `Cargo.toml` differ, or if the `MINISIGN_KEY` secret does not match `UPDATE_PUBKEY`.
3. The workflow builds the GPUI app (as `recorder-rs.exe`) and `recorder-mcp.exe`, signs both (trusted comments `recorder-rs X.Y.Z` and `recorder-mcp X.Y.Z`) in a second job that runs no build code, and creates a **draft** release. The Slint app is never published.
4. Add the Linux AppImage (below) and its `SHA256SUMS`.
5. Attach the ffmpeg source archives ([releasing/ffmpeg-source.md](releasing/ffmpeg-source.md)) and the Ubuntu source packages of the AppImage ([below](#sources-to-attach)). Publishing a binary without them breaks the GPL.
6. Run the pre-publish check ([below](#pre-publish-check)).
7. Publish as a full release, not a pre-release: the updater reads `releases/latest`, which skips drafts and pre-releases.

### AppImage

CI does not build it. Build and sign it on the Linux build machine from the tagged commit.

`DL` is the pinned downloads folder (ffmpeg, appimagetool, runtime, fonts; checked against `packaging/linux/SHA256SUMS`). The pinned Linux ffmpeg is a BtbN daily build that is deleted upstream after about two weeks, so keep this folder: without it, pin a month-end build and collect its sources again. `K` holds `recorder-rs.key` and a `password` file; neither is ever committed or printed. Run from the root of the checkout, as a script (it must stop at the first failure).

```sh
set -euo pipefail
PUB=$(sed -n 's/^pub const UPDATE_PUBKEY: &str = "\(.*\)";.*/\1/p' src/update/mod.rs)
# check FILE COMMENT: FILE.minisig is by our key and carries exactly this trusted comment
check() { [ "$(minisign -V -Q -P "$PUB" -m "$1")" = "$2" ] || { echo "bad signature: $1" >&2; exit 1; }; }
FF=$DL/linux-x64/extracted/ffmpeg-n9.1-55-g7b14643730-linux64-gpl-9.1
python3 packaging/notices.py --target x86_64-unknown-linux-gnu --features gpui-ui,mcp,remote --ffmpeg-dir "$FF" \
  --fonts-dir "$DL/fonts" --out notices.txt
packaging/linux/container-build.sh WORK "$DL" notices.txt out
cd out
cp ../notices.txt THIRD-PARTY-NOTICES-appimage.txt
minisign -S -s "$K/recorder-rs.key" -m recorder-rs-x86_64.AppImage -t "recorder-rs X.Y.Z" < "$K/password"
check recorder-rs-x86_64.AppImage "recorder-rs X.Y.Z"
gh release download vX.Y.Z -p 'recorder-rs.exe*' -p 'recorder-mcp.exe*' --clobber
for f in recorder-rs.exe recorder-rs.exe.minisig recorder-mcp.exe recorder-mcp.exe.minisig; do test -s "$f"; done
check recorder-rs.exe "recorder-rs X.Y.Z"
check recorder-mcp.exe "recorder-mcp X.Y.Z"
sha256sum recorder-rs.exe recorder-mcp.exe recorder-rs-x86_64.AppImage > SHA256SUMS
gh release upload vX.Y.Z recorder-rs-x86_64.AppImage recorder-rs-x86_64.AppImage.minisig THIRD-PARTY-NOTICES-appimage.txt SHA256SUMS --clobber
```

Outside a clone of the public repository, give `gh` `-R <owner>/<repo>`.

### Sources to attach

- Every file listed in [releasing/ffmpeg-source.SHA256SUMS](releasing/ffmpeg-source.SHA256SUMS). The build machine keeps them in `/home/claude-tmp/recorder-rs-gpui/ffsrc/assets/`; the `v0.1.0` release carries the same files (`gh release download v0.1.0`).
- `ubuntu-22.04-sources-for-appimage.tar`: the source packages of the libraries the AppImage copies from its build image (named in its notices). Rebuild it if the image changed.

From the root of the checkout (`UBUNTU_TAR` is the path of that tar):

```sh
set -euo pipefail
SUMS=$PWD/docs/releasing/ffmpeg-source.SHA256SUMS
A=/home/claude-tmp/recorder-rs-gpui/ffsrc/assets
(cd "$A" && sha256sum -c "$SUMS")
(cd "$A" && gh release upload vX.Y.Z $(awk '{print $2}' "$SUMS") -R <owner>/<repo>)
gh release upload vX.Y.Z "$UBUNTU_TAR" -R <owner>/<repo>
```

### Pre-publish check

Compares the digests GitHub reports for the draft's assets with the source list and the draft's `SHA256SUMS`. It must print `ok`.

```sh
set -euo pipefail
T=$(mktemp -d)
gh release download vX.Y.Z -p SHA256SUMS -D "$T" -R <owner>/<repo>
gh release view vX.Y.Z -R <owner>/<repo> --json assets --jq '.assets[] | (.digest | ltrimstr("sha256:")) + "  " + .name' > "$T/have"
test -s "$T/SHA256SUMS"; test -s "$T/have"; test -s docs/releasing/ffmpeg-source.SHA256SUMS
# every wanted "hash  name" line must be among the assets
if cat docs/releasing/ffmpeg-source.SHA256SUMS "$T/SHA256SUMS" | grep -vxFf "$T/have"; then echo "missing or different: the lines above" >&2; exit 1; fi
for n in recorder-rs.exe recorder-mcp.exe recorder-rs-x86_64.AppImage; do grep -q "  $n\$" "$T/SHA256SUMS" || { echo "$n is not in SHA256SUMS" >&2; exit 1; }; done
for n in recorder-rs.exe.minisig recorder-mcp.exe.minisig recorder-rs-x86_64.AppImage.minisig ubuntu-22.04-sources-for-appimage.tar; do
  grep -q "  $n\$" "$T/have" || { echo "$n is not attached" >&2; exit 1; }
done
echo ok
```

## Other packages

Built by hand; each carries `THIRD-PARTY-NOTICES.txt` from `packaging/notices.py` and `recorder-mcp`. Release builds keep the builder's folders out of the binary with `packaging/remap.sh` (the Windows and container scripts do it; for another `cargo build --release` run `. packaging/remap.sh; remap_paths "$PWD"` first).

- AppImage: `packaging/linux/container-build.sh` (or `appimage.sh`, see its header).
- macOS: build as in the README (`--features gpui-ui,mcp,mac-runtime-shaders` without Xcode, after `. packaging/remap.sh; remap_paths "$PWD"`), then `MCP=target/release/recorder-mcp NOTICES=notices.txt packaging/macos/app.sh target/release/recorder-gpui FFMPEG FFPROBE OUT_DIR` with static ffmpeg builds.
- macOS is not ready to publish: unsigned, not notarised, little testing.

## Key rotation

Ship an update signed with the old key that contains the new `UPDATE_PUBKEY` **before** signing any release with the new key. Installs that never saw that update cannot verify the new key and need a manual download.

## Recovery

An update renames `recorder-rs.exe` to `recorder-rs.exe.old` and the download `recorder-rs.exe.new` to `recorder-rs.exe`. If `recorder-rs.exe` is missing after a failed update, rename `recorder-rs.exe.new` to `recorder-rs.exe` (a complete download), or else `recorder-rs.exe.old` back. The app deletes the leftovers on its next start.

## Two curl wrappers (drift risk)

`src/update/source.rs` (updater) and `src/games/net.rs` (game art) both run System32 `curl.exe` with the same hardening: `-q`, https only, hand-followed allow-listed redirects, size caps, timeouts, proxy/CA env scrubbed. They are separate copies with different error types. A hardening change to one must be made to the other.
