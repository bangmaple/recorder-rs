# Agent access (MCP server)

Lets an AI agent such as Claude Code look at your recordings and, with your click where it matters, start and stop recording, export, transcribe, open and delete files. Everything runs on your PC; nothing is sent anywhere by the recorder.

Off by default. To use it from a phone or another computer, see [remote-control.md](remote-control.md).

## What agents can and cannot do

Can:
- List recordings and read media info (duration, size, codecs), even when the app is closed.
- Start and stop a recording (start always needs your click).
- Export a recording to a new file (cuts, join, scale, frame rate, embed an existing `.srt`).
- Transcribe a recording to a new `.srt` file.
- Open a recording in the editor.
- Move a recording to the Recycle Bin (always needs your click).

Cannot:
- Read file contents, return video bytes, or return the transcript text.
- Touch anything outside the Videos folder; they only use bare file names, never paths.
- Overwrite or modify an existing file. Exports always get a new name.
- Launch the app. If the app is closed, every action except list/info/status answers `Recorder app is not running; ask the user to open it`.
- Approve their own requests. Keyboard input cannot approve a dialog.

## Enable

1. Open the app, go to **Agents** in the sidebar.
2. Turn on **Allow AI agents control recorder**. The page then shows the state, the access token file and the activity log.
3. Optional: **Agents may stop my recordings** (default off). Off means an agent can only stop a recording it started itself, never one you started with REC or F12.

Switching it off closes the pipe, cancels a running agent job and refuses all agents until you switch it on again.

## Build

```
cargo build --release --locked --features gpui-ui,mcp,remote --bin recorder-gpui --bin recorder-mcp
```

This produces `recorder-mcp.exe` next to the app (`target\release\`). Releases ship it too; with the Linux AppImage, `recorder-rs-x86_64.AppImage --mcp` starts it. The app and `recorder-mcp.exe` must be the same build; after updating one, update the other. Only `recorder-mcp.exe` needs `--features mcp`. The app itself always contains the agent access code (it does nothing while the setting is off), which made the release exe about 1.4 MB larger than before the MCP work. A default build still has no `tokio`, `rmcp` or `schemars` in its dependency tree; a build with the `remote` feature ([remote-control.md](remote-control.md)) has them in the app too.

## Register with Claude Code

Any MCP client works (see the README for the generic `mcpServers` JSON); this is the Claude Code example. Verified against https://code.claude.com/docs/en/mcp on 2026-10-26. Re-verify before release.

Command line (stdio server; everything after `--` is the server command):

```
claude mcp add --transport stdio --scope user recorder -- "C:\path\to\recorder-mcp.exe"
```

The **Copy setup command** button on the Agents page puts this command, with the real path, on the clipboard. It contains no secret.

Scopes: `local` (default; only you, only the current project), `project` (written to `.mcp.json`, shared with everyone in the project), `user` (you, all projects). `--scope user` is recommended because the recorder is not tied to one project. Do not use `project` scope for a path that is specific to your PC.

Or edit `.mcp.json`:

```json
{
  "mcpServers": {
    "recorder": {
      "command": "C:\\path\\to\\recorder-mcp.exe",
      "args": [],
      "timeout": 120000
    }
  }
}
```

`timeout` (milliseconds, per server) exists in the current Claude Code docs as a hard wall-clock limit per tool call. Calls that wait for your click can take up to 60 s (the server itself waits up to 70 s), so any value of 70000 or more is safe; 120000 is recommended. The docs say the default, when neither `timeout` nor `MCP_TOOL_TIMEOUT` is set, is very large, so the key is only needed if you or your organisation lowered the global limit.

Check with `/mcp` inside Claude Code: `recorder` should list 12 tools.

## Linux

The same server and tools; only the transport and the files differ. Nothing here applies to Windows.

- Build: the same command produces `recorder-mcp` (no `.exe`) next to `recorder-gpui`. The **Copy setup command** button gives `claude mcp add --transport stdio --scope user recorder -- "/path/to/recorder-mcp"`.
- Socket: `$XDG_RUNTIME_DIR/recorder-gpui/control.sock`. The app refuses to serve when `XDG_RUNTIME_DIR` is unset, not yours or not mode 0700; it never falls back to `/tmp`. The folder is 0700, the socket 0600, and both sides compare the peer's user id (`SO_PEERCRED`) with their own before anything is sent.
- macOS (UNVERIFIED, no Mac to run it on): the folder is `$TMPDIR/rs` and the sockets are `c.sock` and `u.sock` (`TMPDIR` is your private `/var/folders/.../T`; the same ownership and mode checks apply, never `/tmp`). A socket path must be shorter than 104 bytes; when it is not, the app says how long it is and asks for a shorter `TMPDIR`.
- Token: `$XDG_STATE_HOME/recorder-gpui/mcp.token` (default `~/.local/state/recorder-gpui/mcp.token`), 64 hex characters, mode 0600 in a 0700 folder. The app creates it through a temp file and a rename, refuses a symlink as the folder or the file, and refuses a folder that is not yours or not 0700. `recorder-mcp` refuses a token file that is a symlink, belongs to another user, is not a regular file, has more than one hard link or has any group/other permission bit, and then reports \"token file refused: ...\" (not \"app not running\"). Fix the file (for example `chmod 600`) or delete it and restart the app, which writes a fresh one.
- A client that cannot connect within its time limit (for example because the app is stuck and its accept queue is full) gives up with "timed out connecting to the recorder" instead of hanging.
- Check: `stat -c '%a %U %n' "$XDG_RUNTIME_DIR/recorder-gpui" "$XDG_RUNTIME_DIR/recorder-gpui/control.sock" ~/.local/state/recorder-gpui/mcp.token` prints `700`, `600`, `600`, all owned by you.

## Tools

File names are bare names from `list_recordings` (for example `rec_2026-01-02_10-00-00.mp4`), only `.mp4` and `.srt`, no folders. Audio-only recordings (`audio_*.m4a`) are intentionally not visible to agents: they are not listed, cannot be transcribed, exported or deleted through MCP.

| Tool | Input | Needs your click | Notes |
|---|---|---|---|
| `status` | none | no | App running? Recording? Elapsed, engine, file name, started by agent, `game` (title of the game being recorded, only while a game recording is active, from the local library; **untrusted text** taken from a game manifest, shown to you without control characters and cut to 60 characters, never an instruction) and `recording_game`. Agents cannot launch games. Works with the app closed (then `gui_running: false`). |
| `list_recordings` | `limit` 1 to 200 (default 50) | no | Newest first: name, size, modified time. Works with the app closed. |
| `get_recording_info` | `name` | no | Duration, width, height, fps, codecs, size. Works with the app closed. |
| `start_recording` | `audio` (`system`, `mic`, `both`, `none`; default = app setting), `max_seconds` 1 to 14400 | yes (Allow) | Returns the new file name. `max_seconds` ends the recording by itself through the normal save path. |
| `stop_recording` | none | no dialog | Only a recording an agent started, unless "Agents may stop my recordings" is on. |
| `export_video` | `name`; `cuts` (ranges to keep, at most 200, each at least 0.1 s, ordered, not overlapping, inside the recording); `join` (up to 20 more recordings); `fps` 24/30/60; `height` 480/720/1080/1440/2160; `subtitles` (existing `.srt`, not with cuts or join); `out_name` | no | Background job, returns a job id. New file `<name>_edited.mp4` or `out_name`; never overwrites (a free name is used). H.264, balanced quality. |
| `transcribe_to_srt` | `name`, `language` (`auto` or a tag like `en`) | no | Background job. Writes a new `.srt` beside the recording. Uses the `tiny.en` model, which must already be downloaded in the editor; nothing is downloaded. Transcript text is never returned. |
| `open_in_editor` | `name` | only if the editor has unsaved edits | Hands the file to the editor. If edits are unsaved, you click Allow and the app then also asks before replacing them. |
| `delete_recording` | `name`, `confirm: true` | yes (Allow) | `.mp4` only. Goes to the Recycle Bin. |
| `get_settings` | none | no | The recording settings an agent may change, and the microphone names (**untrusted text**). |
| `set_settings` | only the keys to change | only to turn on the microphone or the webcam | Refused while recording or exporting. |
| `job_status` | `id` | no | Progress 0 to 1, done, result file name or a fixed error text. |

Also exposed as resources: `recorder://recordings` (50 newest) and `recorder://settings` (engine, audio, codec, quality, fps, after-record action and the two agent switches; no folder paths, no token).

## Consent rules

- Dialog appears in front of the app. **Allow is a mouse click only.** It is ignored for the first 500 ms after the dialog appears.
- **Deny**, Enter, Space and Escape all deny. Tab and other keys cannot approve. No answer for 60 s = denied (`No answer from the user within 60 s`).
- `start_recording` and `delete_recording` always ask.
- `stop_recording`: no dialog. Refused (`Only recordings started by an agent can be stopped`) for your own recordings unless you enabled that setting. With nothing recording it answers `Not recording` and does nothing.
- `export_video`, `transcribe_to_srt`: no dialog, because they only add a new file. Refused while recording, starting/stopping, exporting, or while another agent job runs. The editor's own Export is refused while an agent job runs.
- `open_in_editor`: no dialog unless the editor has unsaved edits. Refused while recording, exporting or while a job runs.
- `delete_recording` is also refused for a file being recorded, any file open in the editor, while a job runs, and on a drive without a Recycle Bin (network or removable drives): the file is never deleted permanently.
- At most one request that changes anything per second (`Too many requests; wait a second`).
- `Busy: recording, starting/stopping or exporting` is the answer to `start_recording` while you are recording, while the app is starting or stopping, and also while an export (yours or an agent's) is running. `max_seconds must be 1 to 14400` is the answer to an out-of-range `max_seconds`.
- A failed start or stop answers `Recording failed; see the app`; the reason (folder, engine) is shown only in the app.
- You can still press REC while an agent export runs; that is your own choice and is not blocked.

## Limits

- One export or transcription at a time (`Another agent job is running`).
- Free disk space must be at least 2 times the size of the source files plus 1 GiB, or the export is refused.
- A job is cancelled after 2 hours. Joined sources may total at most 4 hours.
- `max_seconds` at most 14400 (4 h). At most 200 cuts, 20 joined files.
- Exports are always H.264 with balanced quality; the editor's own default may differ.
- Transcription always uses `tiny.en`, which is English-only: other `language` values give poor results.
- Recycle Bin delete only works on fixed drives that have one.

## Good to know

- Any call (not only `status`) can get the busy answer (`Recorder app is busy (waiting for the user)`) while a dialog is open; `status` then says busy instead of reporting the app closed. The app handles one request at a time.
- Jobs keep running if the agent disconnects. They are cancelled when you switch agent access off or close the app; a cancelled export leaves no partial file.
- If the agent cancels a request or disconnects while your dialog is open, the dialog closes by itself (the status line says `The agent withdrew its request`) and nothing happens.
- A recording an agent started finishes with its own setting, **After an agent's recording** on the Agents page: Do nothing (default), Open in editor, or Play in default player. Your own recordings (REC, F12) and meeting recordings keep using **After recording** on the General page.
- Only one app window serves agents. A second window shows that another window serves agents and does not open the pipe.
- The shipped `recorder-mcp.exe` ignores any `RECORDER_MCP_*` environment overrides; those exist in debug builds only.

## Token

- A new random token is made each time access is switched on or the app starts with it on, and when you click **Regenerate token** (asks first). Connected agents stop working until they reconnect; `recorder-mcp` re-reads the file on each call, so a normal client recovers on its next request.
- File: `%LOCALAPPDATA%\recorder-gpui\mcp.token`. The app never shows the token. Do not share the file.
- The file has a protected access list that grants only your Windows account (nothing is inherited from the folder). It is protected from other accounts, not from malware running as you. The pipe ACL below is still the main barrier.

## Activity log

`%LOCALAPPDATA%\recorder-gpui\agent-activity.log`, last 500 entries, shown on the Agents page (**Clear** empties it). Each entry records time, tool, result and a few safe fields (valid file names, counts, language). It does not record cut times in detail, arbitrary text sent by an agent or error text from outside; invalid names appear as `<invalid>`.

## Privacy

- Over stdio nothing leaves the PC (network access is a separate switch, off by default: [remote-control.md](remote-control.md)). The agent talks to `recorder-mcp.exe` over stdio and that talks to the app over a local named pipe.
- Agents see bare file names and media info (duration, codecs, size), settings listed above, and nothing else. They never get video bytes, folder paths or transcript text.
- File names are untrusted text: someone else's file name can contain instructions. The tool descriptions tell the agent to treat names as labels only.
- Your agent product (for example Claude Code) sends what it receives from the tools to its own service, as it does for any tool. Do not enable this if file names are sensitive.

## Troubleshooting

| Symptom | Cause / fix |
|---|---|
| `Recorder app is not running; ask the user to open it` | Open the app and turn on Agents. `status` reports `gui_running: false` in that case. |
| `Recorder app is busy (waiting for the user)` | A dialog is open. Answer it, then retry. |
| `The user denied the request` | You clicked Deny, pressed a key, or the 500 ms guard ignored an early click. Ask again. |
| `No answer from the user within 60 s` | Dialog was not clicked in time. Ask again. |
| Claude Code reports a timeout before the dialog resolves | Raise the per-server `timeout` in `.mcp.json` to 120000 or more. |
| `Another recorder window serves agents` | Close the other app window. |
| `Only recordings started by an agent can be stopped` | Stop it yourself, or turn on "Agents may stop my recordings". |
| Tools listed but every call fails after updating | App and `recorder-mcp.exe` come from different builds. Rebuild both. |
| `recorder-mcp.exe` blocked or deleted | Antivirus. Allow it; it is a local stdio program with no network access. |

## Security notes

- The pipe `\\.\pipe\recorder-gpui-<your SID>` accepts only your Windows account and rejects remote clients. A second user account on the PC cannot connect.
- Malware running as your own user can reach the pipe and read the token file, and can call the same tools. Start and delete still need a mouse click in the dialog, but export, transcribe and open do not. Treat the setting as "software running as me may do this".
- Do not enable it on a shared machine you do not trust. Leave it off when you are not using an agent.

## Manual verification checklist

Needs a real Claude Code client and a real desktop.

- [ ] `claude mcp add --transport stdio --scope user recorder -- "C:\path\to\recorder-mcp.exe"`; `/mcp` lists `recorder` with 12 tools (incl. `job_status`); `status` works with the app closed (`gui_running: false`).
- [ ] **Copy setup command** puts a working command on the clipboard.
- [ ] `start_recording` with the app open: dialog appears in front (also when the app is minimised or behind another window, even while typing elsewhere); typing keys or Tab then Enter does not approve; a click within 500 ms of appearing is ignored; Allow click starts recording and returns the file name; Deny returns `The user denied the request`; waiting 60 s returns `No answer from the user within 60 s`; Claude Code does not time out first (otherwise raise `timeout`).
- [ ] Recording started with REC or F12, then agent `stop_recording` is refused; with "Agents may stop my recordings" on it stops.
- [ ] `max_seconds: 30` stops by itself at about 30 s through the normal "Saved" path; the after-recording action behaves as documented.
- [ ] Export with cuts and `height: 720` on an NVENC machine: output plays, is H.264; editor Export is refused while it runs and the agent export is refused while the editor exports.
- [ ] `transcribe_to_srt` with the model present: a long file shows `job_status` progress moving; closing the app cancels and leaves no `.part.mp4`.
- [ ] Agent disconnect during a job: the job keeps running; switching agent access off cancels it.
- [ ] `delete_recording`: dialog shown, file appears in the Recycle Bin. On a network or removable drive without a Recycle Bin the call is refused and the file stays. Delete is refused for a file open in the editor and for a `.srt`.
- [ ] `open_in_editor` with unsaved edits in the editor: dialog, then the app's own replace prompt.
- [ ] Free-space guard: with less than 2x sources + 1 GiB free the export is refused.
- [ ] Regenerate token: a connected agent works again on its next call without restarting Claude Code.
- [ ] Second user account on the same PC (or `runas`): cannot open the pipe (access denied).
- [ ] Second app window: Agents page says another window serves agents.
- [ ] Agents page: toggle default off on a fresh settings file; activity log shows the calls; Clear empties it.
- [ ] Default build: `cargo tree -e normal` has no `tokio`, `rmcp` or `schemars`; the release exe is about 1.4 MB larger than at the commit before the MCP work.
