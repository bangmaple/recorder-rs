#!/usr/bin/env python3
"""Writes THIRD-PARTY-NOTICES.txt for one artifact. Every licence text is copied from a file on disk.

  notices.py --target TRIPLE --features F --ffmpeg-dir DIR|none [--source-url URL|none] [--bin NAME] [--fonts-dir DIR]
             [--font-licence FILE]... --out FILE
DIR is the extracted ffmpeg download (none: the package uses the system's ffmpeg). --source-url defaults to the
release of this version for the builds whose source is attached there (docs/releasing/ffmpeg-source.md), else "none". Run it in the repository; cargo stays offline."""
import argparse
import hashlib
import json
import pathlib
import re
import subprocess
import sys

LICENCE_NAME = re.compile(r"(licen[sc]e|copying|copyright|notice|unlicense|patents)([-._].*)?$", re.I)
SOURCE_SUFFIXES = {".rs", ".c", ".h", ".py", ".toml", ".json"}


ROOT = pathlib.Path(__file__).resolve().parent.parent
RELEASES = "https://github.com/bangmaple/recorder-rs/releases/tag/v"


def heading(title):
    return f"\n{'=' * 100}\n{title}\n{'=' * 100}\n"


def read(path):
    return path.read_text(encoding="utf-8", errors="replace")


def licence_files(directory):
    found = []
    for p in sorted(directory.rglob("*")):
        inside = p.relative_to(directory).parts[:-1]
        if p.is_file() and LICENCE_NAME.match(p.name) and p.suffix.lower() not in SOURCE_SUFFIXES and "target" not in inside:
            found.append(p)
    return found


def linked(crates, binary):
    """recorder-gpui depends on the library package, which lists Slint, but links none of it."""
    if binary != "recorder-gpui":
        return crates
    return [c for c in crates if not re.match(r"(i-)?slint($|-)", c["name"])]


def crate_section(crates):
    out = heading("Rust crates compiled into the program")
    texts, bare = {}, []
    for c in crates:
        label = f"{c['name']} {c['version']}"
        out += f"{label}  [{c['license']}]  https://crates.io/crates/{c['name']}/{c['version']}\n"
        files = licence_files(c["dir"])
        if not files:
            bare.append(f"{label} ({c['license']}), {', '.join(c['authors']) or 'authors not stated'}")
        for f in files:
            text = read(f)
            entry = texts.setdefault(hashlib.sha256(text.encode()).hexdigest(), (text, []))
            if label not in entry[1]:
                entry[1].append(label)
    if bare:
        out += "\nThese crates ship no licence file; their licence and authors as their manifest states them "
        out += "(the standard licence texts appear below):\n" + "\n".join(bare) + "\n"
    for text, names in texts.values():
        out += heading("Used by: " + ", ".join(names)) + text.rstrip() + "\n"
    return out


def own_section():
    """This project's licence, and the icon and theme licences of ui/ (compiled into the program, not crates)."""
    out = heading("recorder-rs itself: PolyForm Strict License 1.0.0") + read(ROOT / "LICENSE")
    for name, rel in (("Lucide icons", "ui/icons/LICENSE-lucide"), ("slintcn theme", "ui/theme/LICENSE-slintcn")):
        out += heading(name) + read(ROOT / rel)
    return out


def web_section(features):
    """The npm packages bundled into the phone page (web/dist, feature `remote`); vite writes licences.txt."""
    if "remote" not in features.split(","):
        return ""
    out = heading("JavaScript and CSS in the phone web page")
    return out + read(ROOT / "web/dist/licences.txt") + "\n" + read(ROOT / "web/licences-css.txt")


def default_source_url():
    return RELEASES + re.search(r'^version = "([^"]+)"', read(ROOT / "Cargo.toml"), re.M)[1]


# the builds docs/releasing/ffmpeg-source.md has the source of
SOURCED = ("ffmpeg-n9.1-55-g7b14643730-linux64-gpl-9.1", "ffmpeg-n9.1-7-gb19b76de55-win64-gpl-shared-9.1")


def source_for(directory, given):
    return given or (default_source_url() if directory.name in SOURCED else "none")


def ffmpeg_section(directory, source_url):
    licence = next((directory / n for n in ("LICENSE.txt", "LICENSE", "COPYING.GPLv3") if (directory / n).is_file()), None)
    if licence is None or "GNU GENERAL PUBLIC LICENSE" not in read(licence):
        sys.exit(f"{directory}: no GPL licence file from the ffmpeg download")
    readme = read(directory / "README.txt") if (directory / "README.txt").is_file() else ""
    commit = re.search(r"-g([0-9a-f]{8,})", directory.name)
    stated = re.search(r"Source Code:\s*(\S+)", readme)
    upstream = f"https://github.com/FFmpeg/FFmpeg/commit/{commit[1]}" if commit else stated[1] if stated else None
    if upstream is None:
        sys.exit(f"{directory}: cannot tell which ffmpeg source this build was made from")
    out = heading("FFmpeg (ffmpeg and ffprobe): GNU General Public License version 3")
    out += f"Build: {directory.name}\nFFmpeg source revision: {upstream}\n"
    out += "ffmpeg and ffprobe are separate programs that recorder-rs starts; they are not part of its code.\n\n"
    if source_url == "none":
        out += "NOT FOR DISTRIBUTION: no place offering the Corresponding Source has been set up. "
        out += "Do not give this program to anyone.\n"
    else:
        out += "The Corresponding Source of these exact binaries (FFmpeg, the libraries built into it and the build "
        out += f"scripts) is offered at no charge, from the same place as the program (GPLv3 section 6d):\n{source_url}\n"
    out += heading("GPL version 3, as shipped with this ffmpeg build") + read(licence)
    if readme:
        out += heading("README of this ffmpeg build (configuration and libraries with their versions)") + readme
    return out


def cargo(*args):
    return subprocess.run(["cargo", *args, "--offline", "--locked"], check=True, capture_output=True, encoding="utf-8").stdout


def cargo_crates(target, features):
    meta = json.loads(cargo("metadata", "--format-version", "1", "--filter-platform", target, "--features", features))
    packages = {(p["name"], p["version"]): p for p in meta["packages"] if p["source"]}
    listed = cargo("tree", "-e", "normal", "--target", target, "--features", features, "--prefix", "none", "--format", "{p}")
    keys = {(m[1], m[2]) for m in (re.match(r"(\S+) v(\S+)", line) for line in listed.splitlines()) if m}
    return [
        {"name": n, "version": v, "license": p["license"] or "see files", "authors": p["authors"],
         "dir": pathlib.Path(p["manifest_path"]).parent}
        for (n, v), p in sorted((k, packages[k]) for k in keys if k in packages)
    ]


def rust_std_section():
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], check=True, capture_output=True, encoding="utf-8").stdout.strip()
    doc = pathlib.Path(sysroot) / "share/doc/rust"
    files = sorted((doc / "licenses").glob("*")) if (doc / "licenses").is_dir() else []
    if not files:
        sys.exit(f"{doc}: the Rust toolchain's licence files are missing")
    out = heading("Rust standard library (https://github.com/rust-lang/rust)")
    for f in files:
        out += heading(f.name) + read(f)
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--target", required=True)
    ap.add_argument("--features", required=True)
    ap.add_argument("--bin", default="recorder-gpui")
    ap.add_argument("--ffmpeg-dir", required=True)
    ap.add_argument("--source-url")
    ap.add_argument("--fonts-dir", type=pathlib.Path)
    ap.add_argument("--font-licence", action="append", default=[], type=pathlib.Path)
    ap.add_argument("--out", required=True, type=pathlib.Path)
    a = ap.parse_args()
    ffmpeg = None if a.ffmpeg_dir == "none" else pathlib.Path(a.ffmpeg_dir).resolve()
    if ffmpeg:
        a.source_url = source_for(ffmpeg, a.source_url)
    out = "recorder-rs: third-party software in this program, and its licences\n"
    out += own_section()
    if ffmpeg:
        out += ffmpeg_section(ffmpeg, a.source_url)
    fonts = ([a.fonts_dir / "OFL.txt"] if a.fonts_dir else []) + a.font_licence
    for f in fonts:
        out += heading(f"Caption fonts (Noto): {f.parent.name}/{f.name}") + read(f)
    out += crate_section(linked(cargo_crates(a.target, a.features), a.bin))
    out += web_section(a.features)
    out += rust_std_section()
    a.out.write_text(out, encoding="utf-8")
    if a.source_url == "none":
        print("warning: no --source-url: this artifact must not be given to anyone", file=sys.stderr)
    print(f"{a.out}: {len(out.encode())} bytes")


if __name__ == "__main__":
    main()
