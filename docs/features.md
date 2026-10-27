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
