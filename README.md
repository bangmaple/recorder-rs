<h1 align="center">recorder-rs</h1>

<p align="center">A screen recorder with a built-in editor that AI agents can drive, with your click where it matters.<br>Written in Rust. Recordings stay on your computer.</p>

<p align="center">
  <img alt="Windows" src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078d4">
  <img alt="Linux" src="https://img.shields.io/badge/Linux-Wayland%20%7C%20X11-333333">
  <img alt="macOS" src="https://img.shields.io/badge/macOS-experimental-999999">
  <a href="LICENSE"><img alt="Licence" src="https://img.shields.io/badge/licence-PolyForm%20Strict%201.0.0-b4441d"></a>
</p>

> **Source-available, not open source.** You may use it for noncommercial purposes. You may not redistribute it or make changed versions. See [Licence](#licence).

## Features

| | Windows | Linux | macOS |
|---|:---:|:---:|:---:|
| Record the full screen | yes | yes | yes |
| System sound and microphone | yes | yes | yes |
| Pause, resume, screenshot | yes | yes | yes (screenshot not tried) |
| Record a window | yes | Wayland only; tested in a virtual machine only | yes |
| Record an area | yes | no | yes |
| Webcam bubble, camera and HDMI capture | yes | no | no |
| Mouse highlights and text overlays | yes | no | no |
| Region screenshot | yes | yes; tested in a virtual machine only (Wayland) | not tried |
| Game library | yes | no | no |
| In-app updates (not tried yet) | yes | AppImage only | no (download by hand) |
| Record only one app's sound | yes | yes | yes, new and little tested |
| Meeting detection and recording | yes | yes (asks first) | yes, macOS 14.2+, new and little tested |
| On-screen strip while recording | yes | GNOME only | yes |
| Global shortcuts (F12 family) | yes | through the desktop's shortcut portal | no |
| Editor: cuts, join, scale, frame rate, subtitles export | yes | yes | yes |
| After-recording steps (trim idle time, title card, shrink, narrate) | yes | yes | yes |
| Speech-to-text subtitles (Whisper, on your PC) | yes | yes | yes |
| MCP server for AI agents | yes | yes | yes |

Interface languages: English, Tiếng Việt, Français, 日本語, 简体中文.

### What has and has not been verified

This is early software (version 0.2). "yes" above means the code is there, not that every case was tried.

- **Linux**: a packaged build was run on Fedora in a virtual machine: recording with sound, the saved file, notifications and copy. Other distributions and desktops are untested. Stock GNOME has no tray.
- **Windows**: a build was run in a Windows 11 virtual machine and recorded video. **System sound capture was not verified** there. Real hardware encoders, webcams, HDMI devices and games have had little or no testing.
- **Newer additions**: recording one window and region screenshots on Linux were tried only on Fedora (GNOME, Wayland) in a virtual machine. Screenshots on macOS and region screenshots on Linux X11 or KDE were never run. In-app updating has not yet updated a real install on any system.
- **macOS**: experimental. It compiles and parts were tried on one Intel Mac; it is not signed or notarised and no package is published.

Please expect bugs, and check a short test recording before you rely on it.

## Install

Downloads are on the [releases page](https://github.com/bangmaple/recorder-rs/releases). The programs are not code-signed.

- **Windows**: `recorder-rs.exe` (ffmpeg is inside). For AI agents also download `recorder-mcp.exe` from the same release.
- **Linux**: `recorder-rs-x86_64.AppImage` (ffmpeg and the MCP server are inside). `chmod +x` it and run it.
- **Linux (RPM)**: `recorder-rs-0.1.0-1.fc45.x86_64.rpm` for Fedora, from the [v0.1.0 release](https://github.com/bangmaple/recorder-rs/releases/tag/v0.1.0) (no newer RPM yet).
- **macOS** (Intel, not signed): `recorder-rs-macos-x86_64.zip` from the [v0.1.0 release](https://github.com/bangmaple/recorder-rs/releases/tag/v0.1.0). ffmpeg is not inside: download it from the About page in the app.

## Build from source

You need a current stable [Rust](https://rustup.rs) toolchain. Without a package, `ffmpeg` and `ffprobe` (built with libass) must be on your `PATH`.

```sh
# Ubuntu 24.04; other distributions have the same libraries under their own names
sudo apt install build-essential cmake pkg-config clang libclang-dev \
  libpipewire-0.3-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libwayland-dev \
  libfontconfig-dev libfreetype-dev ffmpeg pulseaudio-utils

cargo build --release --locked --features gpui-ui,mcp,remote --bin recorder-gpui --bin recorder-mcp
./target/release/recorder-gpui
```

On Windows use the MSVC toolchain with the Windows SDK.

On macOS you need `cmake` and either Xcode or the Command Line Tools. The Command Line Tools have no `metal` shader compiler, so add the `mac-runtime-shaders` feature (the shaders are then compiled when the app starts):

```sh
brew install cmake ffmpeg
cargo build --release --locked --features gpui-ui,mcp,remote,mac-runtime-shaders --bin recorder-gpui --bin recorder-mcp
```

Only build the two binaries named above: a plain `cargo build` builds the older interface, which is kept in the source but not released.

## Permissions

The app asks your system only for what a recording needs.

- **Linux (Wayland)**: the screen-sharing dialog of your desktop (XDG desktop portal), and the shortcuts and screenshot portals when you use them.
- **macOS**: Screen Recording and, if you record your voice, Microphone; recording one app's sound also asks for System Audio Recording (System Settings > Privacy & Security).
- **Windows**: no prompt for screen capture; microphone access follows Windows privacy settings.

## Use it with any AI agent

`recorder-mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server over stdio. It works with any MCP client.

**1.** Open the recorder, go to **Agents** and turn on **Allow AI agents control recorder** (it is off by default).

**2.** Add this to your client's MCP configuration, with the real path. (For Claude Code, **Copy setup command** on the Agents page gives the whole command.)

Linux AppImage:

```json
{
  "mcpServers": {
    "recorder": {
      "command": "/absolute/path/to/recorder-rs-x86_64.AppImage",
      "args": ["--mcp"]
    }
  }
}
```

Windows:

```json
{
  "mcpServers": {
    "recorder": {
      "command": "C:\\absolute\\path\\to\\recorder-mcp.exe",
      "args": []
    }
  }
}
```

Built from source (Linux or macOS): use `"command": "/absolute/path/to/recorder-rs/target/release/recorder-mcp"` with `"args": []`.

If your client limits how long a tool call may take, allow at least 70 seconds: calls that wait for your click can take that long.

**3.** Keep the recorder open and ask your agent, for example, "record my screen for 30 seconds".

The app and `recorder-mcp` must come from the same release or build. On Windows, `get_recording_info` needs `ffprobe` on your `PATH` when `recorder-mcp.exe` is used alone.

| Tool | What it does | Needs your click |
|---|---|---|
| `status` | Is the app open and recording? | no |
| `list_recordings` | File names, sizes and times in your Videos folder | no |
| `get_recording_info` | Duration, size, codecs of one file | no |
| `start_recording` | Start recording (`audio`, `max_seconds`) | **yes** |
| `stop_recording` | Stop a recording the agent started | no |
| `export_video` | Cut, join, scale into a new file | no |
| `transcribe_to_srt` | Write subtitles beside a recording | no |
| `open_in_editor` | Open a file in the editor | only with unsaved edits |
| `delete_recording` | Move a recording to the Recycle Bin / trash | **yes** |
| `job_status` | Progress of an export or transcription | no |
| `get_settings` | Recording settings and microphone names | no |
| `set_settings` | Change recording settings | to turn on the microphone or webcam |

Agents never receive video bytes, transcript text or folder paths, and cannot approve their own requests. Details and limits: [docs/mcp.md](docs/mcp.md). Instructions for coding agents working on this source: [AGENTS.md](AGENTS.md).

## Command line

`recorder-gpui --toggle | --pause | --screenshot | --status | --show` talks to the running app, which is handy for desktop shortcuts. With the AppImage pass the same options to it.

## Network and privacy

There is no account and no telemetry, and recordings are not uploaded. The Windows program and the Linux AppImage check this repository's GitHub releases for a new version (turn off **Check automatically** to stop that) and install one only when you ask and its signature matches; the RPM, macOS and source builds do not update themselves. Otherwise the app goes online only for things you ask for or that a feature needs: downloading speech models (Hugging Face) or an ffmpeg build, and game artwork (Steam) for the Windows game library. Your AI agent sends what the MCP tools return to its own service, as with any tool.

## Licence

recorder-rs is © its author and licensed under the [PolyForm Strict License 1.0.0](LICENSE). In plain words (the licence text is what counts):

- You **may** use it for noncommercial purposes: personal use, study, research, and use by charities, schools and public institutions.
- You **may not** use it commercially, distribute it, or make changes or new works based on it.
- It comes with **no warranty** and no liability.

For anything else, ask the author.

### Third-party parts keep their own licences

- **FFmpeg** (bundled in the downloads) is a separate program under the **GNU GPL v3**. Its exact corresponding source is attached to each release: see [docs/releasing/ffmpeg-source.md](docs/releasing/ffmpeg-source.md).
- **Slint** is used by the older interface in this source tree under the [Slint Royalty-free License 2.0](https://slint.dev).
- Rust crates, Lucide icons, slintcn theme and Noto fonts: each package contains `THIRD-PARTY-NOTICES.txt` with the full texts (in the app: About > Licences). The web interface's npm packages: [web/THIRD-PARTY-NOTICES.txt](web/THIRD-PARTY-NOTICES.txt).

<p><a href="https://slint.dev"><img alt="Made with Slint" src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png" height="60"></a></p>
