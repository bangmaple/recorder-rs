# FFmpeg corresponding source

The downloads bundle `ffmpeg` and `ffprobe` from [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds) (GPL v3), run as separate programs. Whoever gets a binary must be able to get the exact source from the same place (GPLv3 section 6d), so **every release that carries these binaries also carries the archives below** as release assets. Do not rely on upstream links: BtbN deletes daily builds.

| Package | BtbN release tag | Build | FFmpeg commit |
|---|---|---|---|
| Linux AppImage | `autobuild-2026-12-22-12-44` | `n9.1-55-g7b14643730` linux64 gpl | `7b14643730` |
| Windows exe | `autobuild-2026-11-30-12-45` | `n9.1-7-gb19b76de55` win64 gpl-shared | `b19b76de55` |

The archives hold the FFmpeg source at both commits, the BtbN build scripts at both tags, and the source of every library those scripts download (at the commits they pin). Their names, sizes and SHA-256 are in [ffmpeg-source.SHA256SUMS](ffmpeg-source.SHA256SUMS). Upload every file listed there to the release, check with `sha256sum -c`, and only then publish.

A release must not bundle any other ffmpeg build (in particular not the gyan.dev builds, whose complete source is not available) until its sources are collected the same way and this page, the checksums and the pins in `packaging/*/SHA256SUMS` are updated together.

The AppImage also copies a few libraries and programs from the Ubuntu 22.04 build image; `THIRD-PARTY-NOTICES.txt` inside it names each source package and version. Attach those source packages (`apt-get source <package>=<version>`) to the release as well.
