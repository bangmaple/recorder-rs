# Recording follow-ups

Two settings decide what happens after a recording stops.

## After an agent's recording

Agents page, **After an agent's recording**: Do nothing (default), Open in editor, or Play in default player.

- It applies only to a recording an AI agent started. Recordings you start (REC, F12) and meeting recordings keep using **After recording** on the General page.
- It is saved with the other settings, can be changed while recording, and an older settings file without it means Do nothing.

## Text transcript after each recording

General page, **Create a text transcript (.srt) after each recording**. On by default, for every recording, including ones an agent started.

- When a recording has stopped successfully and the file is not empty, a transcript is written next to it as `<recording name>.srt`. An existing `.srt` is never overwritten: the next free name (`name_2.srt`) is used.
- It uses the local tiny.en whisper model with automatic language detection, on the GPU first and once more on the CPU if that fails. It runs in the background at below-normal priority.
- The model is never downloaded for you. If it is missing the transcript is skipped and the status line says so once per run of the app. Download it in Editor > Output > Subtitles.
- Only one transcript is made at a time. It waits while a recording is starting, running or stopping, while the editor exports, and while an agent job runs. Starting a new recording stops a running transcript (its partial file is deleted) and queues it again for later.
- At most three recordings wait; beyond that the oldest is dropped. Recordings shorter than 2 seconds or without an audio track are skipped.
- Closing the app cancels it and waits at most 2 seconds.
- The status line says `Transcript saved <name>.srt` or `Transcript failed`. Paths and transcript text are never shown or logged. The Videos page lists only videos, so the `.srt` does not appear there.

## Recording a game

Games page, **Record** on a game that is running. The window of the game is captured (not the desktop), at most 1920x1080 and 60 fps, H.264, with the fastest encoder preset (`-preset p1` on NVENC, `-quality speed` on AMD, `ultrafast` in software), and the game's own sound plus the microphone.

- **Priority.** ffmpeg keeps normal priority. Below normal was tried first and dropped: a game that saturates the CPU would starve ffmpeg's capture and mux threads (dropped frames, audio that falls behind), and nothing measured shows the game gaining from it. The fast preset is what keeps the load on the game low. Unverified without a real game; revisit with the checklist.
- **Running game.** A process counts as the game only when its image sits in the game's install folder (checked once per process); crash handlers, renamed copies and a same-named program elsewhere never do. A process id is remembered with its creation time, so a reused id is never mistaken for the game.
- **Window changes.** When the captured window closes, the recording continues in a new file (`Title - date time (2).mp4`) only if the same process still runs and shows another window, and only if the file before it ran at least 3 seconds. Otherwise the recording ends and the status line shows why. At most 20 files per session. A launcher that outlives the game does not start a new file.
- **Agents.** The `status` tool reports `game` only while a game is being recorded, as untrusted text.
