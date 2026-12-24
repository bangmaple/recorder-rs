# Releasing

The in-app updater downloads `recorder-rs.exe`, `recorder-rs.exe.minisig` and `SHA256SUMS` from the latest GitHub release and checks the minisign signature against a public key compiled into the app. It stays off while `UPDATE_REPO` or `UPDATE_PUBKEY` in `src/update/mod.rs` is empty.

## One-time setup

1. Generate the key pair (minisign 0.12, `winget install jedisct1.minisign`):
   `minisign -G -p recorder-rs.pub -s recorder-rs.key` (set a password).
2. Put line 2 of `recorder-rs.pub` (starts `RW`) into `UPDATE_PUBKEY`, and `<owner>/<repo>` into `UPDATE_REPO`.
3. In the repo secrets add `MINISIGN_KEY` (the full contents of `recorder-rs.key`) and `MINISIGN_PASSWORD`.
4. Back up `recorder-rs.key` and its password offline. Losing them means shipping a new build by hand.
5. Enable immutable releases in the repo settings, so a published release's assets cannot be swapped.
6. Copy `docs/releasing/release.yml.example` to `.github/workflows/release.yml`, pin the actions to commit SHAs, and pin the minisign zip SHA-256.

`SHA256SUMS` must be ASCII with a line `<64 hex>  recorder-rs.exe` (the example writes it with `sha256sum`).

## Release

1. Set `version` in `Cargo.toml` to `X.Y.Z` and commit.
2. Tag `vX.Y.Z` and push the tag. The workflow fails if the tag and `Cargo.toml` differ.
3. The workflow builds the GPUI app (as `recorder-rs.exe`) and `recorder-mcp.exe`, signs (trusted comment `recorder-rs X.Y.Z`) and creates a **draft** release. The Slint app is never published.
4. Attach the ffmpeg source archives to the draft ([releasing/ffmpeg-source.md](releasing/ffmpeg-source.md)), then publish. Publishing a binary without them breaks the GPL.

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
